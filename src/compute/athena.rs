//! Amazon Athena's DuckDB engine as an execution target: experimental, as
//! the engine itself is in preview (`docs/adr/0001-*`, phase B).
//!
//! A run is four calls to `athena.<region>.amazonaws.com`, each signed with
//! credentials found for that call (`storage::aws`):
//! `StartQueryExecution`, `GetQueryExecution` until the query ends, then
//! `GetQueryResultStream`, which returns the result as an Arrow IPC stream.
//! The SQL is sent as written: the workgroup must run DuckDB, and opening
//! the target checks that it does (`GetWorkGroup`).
//!
//! Only Athena-managed query results can be streamed, so a workgroup that
//! writes results to a bucket of its own is refused once the query says so.
//!
//! It has run against a real DuckDB workgroup on AWS, by hand. The tests
//! answer from a script, so they need no account and make no request.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::compute::execution::{Execution, Target};
use crate::compute::provider::{Capabilities, ExecutionProvider, Ran};

/// The most result bytes read from one query. The result is held in memory
/// while it is read (`compute::provider`), so there has to be an end to it.
const MAX_RESULT_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum wall-clock time to wait for an Athena query to finish before
/// giving up on polling.
const MAX_POLL_WAIT: Duration = Duration::from_secs(10 * 60);

/// An Athena workgroup, as `athena://<region>/<workgroup>` names it: the
/// form AWS's own DuckDB extension attaches one by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Workgroup {
    pub region: String,
    pub name: String,
}

impl Workgroup {
    /// `rest` is what follows `athena://`.
    pub(crate) fn parse(rest: &str) -> Result<Self, String> {
        let shape = "An Athena target is athena://REGION/WORKGROUP";
        let (region, name) = rest.split_once('/').ok_or(shape)?;
        // The region becomes part of a host name, the workgroup part of a
        // request; neither is taken on trust.
        let region_ok = !region.is_empty()
            && region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let name_ok = !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !region_ok || !name_ok {
            return Err(shape.to_string());
        }
        Ok(Self {
            region: region.to_string(),
            name: name.to_string(),
        })
    }
}

pub(crate) struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    /// The length the server said the body has, when it said.
    pub length: Option<u64>,
}

/// How a request reaches Athena: over HTTPS, or a test's script.
pub(crate) trait Transport: Send {
    /// One of Athena's JSON operations, by name.
    fn call(&self, operation: &str, body: &Value) -> Result<Reply>;

    /// `GetQueryResultStream` for the query `id`.
    fn result_stream(&self, id: &str) -> Result<Reply>;
}

struct Https {
    region: String,
}

impl Https {
    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
        limit: u64,
    ) -> Result<Reply> {
        static HTTP: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_global(Some(Duration::from_secs(120)))
                .build()
                .into()
        });
        let host = format!("athena.{}.amazonaws.com", self.region);
        let url = format!("https://{host}{path}");
        let credentials = crate::storage::aws::credentials()?;
        let signed = crate::storage::aws::sign(
            &credentials,
            "athena",
            &self.region,
            method,
            &host,
            path,
            headers,
            body,
            chrono::Utc::now(),
        );
        let mut response = if method == "POST" {
            let mut request = HTTP.post(&url);
            for (name, value) in &signed {
                request = request.header(name, value);
            }
            request.send(body)?
        } else {
            let mut request = HTTP.get(&url);
            for (name, value) in &signed {
                request = request.header(name, value);
            }
            request.call()?
        };
        let status = response.status().as_u16();
        let length = response.body().content_length();
        let body = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => anyhow!(
                    "The result is larger than {} MiB, the most read from Athena; narrow the query",
                    limit / (1024 * 1024)
                ),
                other => other.into(),
            })?;
        Ok(Reply {
            status,
            body,
            length,
        })
    }
}

impl Transport for Https {
    fn call(&self, operation: &str, body: &Value) -> Result<Reply> {
        let headers = [
            (
                "content-type".to_string(),
                "application/x-amz-json-1.1".to_string(),
            ),
            (
                "x-amz-target".to_string(),
                format!("AmazonAthena.{operation}"),
            ),
        ];
        self.send(
            "POST",
            "/",
            &headers,
            body.to_string().as_bytes(),
            16 * 1024 * 1024,
        )
    }

    fn result_stream(&self, id: &str) -> Result<Reply> {
        // The id goes into the path as it is, so it must need no encoding.
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            bail!("Athena named the query {id:?}, which is not an id this reads results by");
        }
        self.send(
            "GET",
            &format!("/query-executions/{id}/result-stream"),
            &[],
            b"",
            MAX_RESULT_BYTES,
        )
    }
}

pub(crate) struct Athena {
    workgroup: Workgroup,
    /// The engine the workgroup says it runs, as Athena words it.
    engine_version: String,
    transport: Box<dyn Transport>,
    /// The query being waited on, for `cancel`.
    running: Mutex<Option<String>>,
}

impl Athena {
    /// The target for `workgroup`, if it runs DuckDB.
    pub(crate) fn open(workgroup: Workgroup) -> Result<Self> {
        let transport = Https {
            region: workgroup.region.clone(),
        };
        Self::on(workgroup, Box::new(transport))
    }

    pub(crate) fn on(workgroup: Workgroup, transport: Box<dyn Transport>) -> Result<Self> {
        let described = call(
            transport.as_ref(),
            "GetWorkGroup",
            &json!({"WorkGroup": workgroup.name}),
        )?;
        let engine_version = described["WorkGroup"]["Configuration"]["EngineVersion"]
            ["EffectiveEngineVersion"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if !engine_version.eq_ignore_ascii_case("DuckDB") {
            let runs = if engine_version.is_empty() {
                "does not say which engine it runs".to_string()
            } else {
                format!("runs {engine_version}")
            };
            bail!(
                "Athena workgroup {} {runs}; DuckLocal sends DuckDB SQL as written, so the \
                 workgroup's engine version must be DuckDB",
                workgroup.name
            );
        }
        Ok(Self {
            workgroup,
            engine_version,
            transport,
            running: Mutex::new(None),
        })
    }

    fn call(&self, operation: &str, body: &Value) -> Result<Value> {
        call(self.transport.as_ref(), operation, body)
    }

    /// Wait for the query `id` to end, and return what Athena says of it.
    fn finished(&self, id: &str) -> Result<Value> {
        self.finished_within(id, MAX_POLL_WAIT)
    }

    fn finished_within(&self, id: &str, timeout: Duration) -> Result<Value> {
        let deadline = Instant::now() + timeout;
        let mut wait = Duration::from_millis(50);
        loop {
            let described = self.call("GetQueryExecution", &json!({"QueryExecutionId": id}))?;
            let execution = &described["QueryExecution"];
            let status = &execution["Status"];
            match status["State"].as_str().unwrap_or_default() {
                "SUCCEEDED" => return Ok(execution.clone()),
                "FAILED" | "CANCELLED" => {
                    let reason = status["AthenaError"]["ErrorMessage"]
                        .as_str()
                        .or_else(|| status["StateChangeReason"].as_str())
                        .unwrap_or("Athena gave no reason");
                    if status["State"] == "CANCELLED" {
                        bail!("The query was cancelled on Athena: {reason}");
                    }
                    bail!("{reason}");
                }
                "QUEUED" | "RUNNING" => {}
                other => bail!("Athena reported a query state this does not know: {other:?}"),
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.call("StopQueryExecution", &json!({"QueryExecutionId": id}));
                bail!(
                    "Athena query {id} did not finish within {} seconds",
                    timeout.as_secs()
                );
            }
            std::thread::sleep(wait.min(deadline - now));
            wait = (wait * 2).min(Duration::from_secs(2));
        }
    }

    fn result(&self, id: &str, execution: &Value) -> Result<Ran> {
        if execution["ManagedQueryResultsConfiguration"]["Enabled"] != true {
            bail!(
                "Athena workgroup {} keeps query results in a bucket of its own, and only \
                 Athena-managed results can be read as Arrow. The query ran as {id}; its \
                 result is in that bucket",
                self.workgroup.name
            );
        }
        let reply = self.transport.result_stream(id)?;
        if reply.status != 200 {
            bail!(refusal("GetQueryResultStream", &reply));
        }
        // A dropped connection can end the stream between batches, which
        // reads as a shorter result and not as an error.
        if reply
            .length
            .is_some_and(|length| length != reply.body.len() as u64)
        {
            bail!(
                "The result of {id} stopped at {} of {} bytes",
                reply.body.len(),
                reply.length.unwrap_or_default()
            );
        }
        let reader =
            arrow_ipc::reader::StreamReader::try_new(std::io::Cursor::new(reply.body), None)
                .map_err(|e| anyhow!("The result of {id} is not an Arrow stream: {e}"))?;
        let schema = reader.schema();
        let batches = reader
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow!("The result of {id} could not be read: {e}"))?;
        Ok(Ran {
            schema,
            batches,
            execution_id: Some(id.to_string()),
            usage: Some(execution["Statistics"].clone()).filter(Value::is_object),
        })
    }
}

/// A JSON operation's answer, or Athena's refusal as an error.
fn call(transport: &dyn Transport, operation: &str, body: &Value) -> Result<Value> {
    let reply = transport.call(operation, body)?;
    if reply.status != 200 {
        bail!(refusal(operation, &reply));
    }
    if reply.body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&reply.body)
        .map_err(|e| anyhow!("Athena's answer to {operation} is not JSON: {e}"))
}

/// What Athena said when it refused `operation`.
fn refusal(operation: &str, reply: &Reply) -> String {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    // `com.amazonaws.athena#InvalidRequestException` names itself after the `#`.
    let kind = body["__type"]
        .as_str()
        .map(|kind| kind.rsplit('#').next().unwrap_or(kind))
        .unwrap_or("no reason given");
    let message = body["message"]
        .as_str()
        .or_else(|| body["Message"].as_str())
        .unwrap_or_default();
    format!(
        "Athena refused {operation} ({} {kind}){}{message}",
        reply.status,
        if message.is_empty() { "" } else { ": " }
    )
}

/// 32 characters no other request has used: Athena runs a query once per token.
fn request_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no randomness for a request token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl ExecutionProvider for Athena {
    fn execution(&self) -> Execution {
        Target::Athena.execution_at(&self.workgroup, &self.engine_version)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            multiple_statements: false,
            cancellation: true,
        }
    }

    fn run(&self, sql: &str) -> Result<Ran> {
        let started = self.call(
            "StartQueryExecution",
            &json!({
                "QueryString": sql,
                "WorkGroup": self.workgroup.name,
                "ClientRequestToken": request_token()?,
            }),
        )?;
        let id = started["QueryExecutionId"]
            .as_str()
            .ok_or_else(|| anyhow!("Athena started a query and did not name it"))?
            .to_string();
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        let ran = self
            .finished(&id)
            .and_then(|execution| self.result(&id, &execution));
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = None;
        ran
    }

    fn cancel(&self) -> Result<()> {
        let running = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(id) = running {
            self.call("StopQueryExecution", &json!({"QueryExecutionId": id}))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use duckdb::arrow::array::{ArrayRef, Int64Array, StringArray};
    use duckdb::arrow::datatypes::{DataType, Field, Schema};
    use duckdb::arrow::record_batch::RecordBatch;

    use super::*;

    /// Answers each call from a queue, in order, and keeps what it was sent.
    #[derive(Clone, Default)]
    struct Script {
        replies: Arc<Mutex<VecDeque<Reply>>>,
        sent: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl Script {
        fn of(replies: Vec<Reply>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies.into())),
                sent: Arc::default(),
            }
        }

        fn next(&self, operation: &str, body: Value) -> Result<Reply> {
            self.sent
                .lock()
                .unwrap()
                .push((operation.to_string(), body));
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow!("the script has no answer left for {operation}"))
        }

        fn operations(&self) -> Vec<String> {
            self.sent
                .lock()
                .unwrap()
                .iter()
                .map(|(op, _)| op.clone())
                .collect()
        }
    }

    impl Transport for Script {
        fn call(&self, operation: &str, body: &Value) -> Result<Reply> {
            self.next(operation, body.clone())
        }

        fn result_stream(&self, id: &str) -> Result<Reply> {
            self.next("GetQueryResultStream", json!(id))
        }
    }

    fn ok(body: Value) -> Reply {
        let body = body.to_string().into_bytes();
        Reply {
            status: 200,
            length: Some(body.len() as u64),
            body,
        }
    }

    fn workgroup_on(engine: &str) -> Reply {
        ok(json!({"WorkGroup": {"Configuration": {"EngineVersion": {
            "SelectedEngineVersion": engine, "EffectiveEngineVersion": engine,
        }}}}))
    }

    fn state(state: &str, managed: bool) -> Reply {
        ok(json!({"QueryExecution": {
            "QueryExecutionId": "q-1",
            "Status": {"State": state},
            "ManagedQueryResultsConfiguration": {"Enabled": managed},
            "Statistics": {"DpuCount": 4.0, "DpuConsumedInMillis": 1200, "DataScannedInBytes": 2048},
        }}))
    }

    /// `(1, 'Ada')` and `(2, NULL)` as Athena would stream them.
    fn stream() -> Reply {
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("name", DataType::Utf8, true),
        ]));
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef,
                Arc::new(StringArray::from(vec![Some("Ada"), None])) as ArrayRef,
            ],
        )
        .unwrap();
        let mut body = Vec::new();
        {
            let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut body, &schema).unwrap();
            writer.write(&batch).unwrap();
            writer.finish().unwrap();
        }
        Reply {
            status: 200,
            length: Some(body.len() as u64),
            body,
        }
    }

    fn lake() -> Workgroup {
        Workgroup::parse("us-east-1/lake").unwrap()
    }

    fn opened(mut replies: Vec<Reply>) -> (Athena, Script) {
        replies.insert(0, workgroup_on("DuckDB"));
        let script = Script::of(replies);
        let athena = Athena::on(lake(), Box::new(script.clone())).unwrap();
        (athena, script)
    }

    #[test]
    fn a_target_names_a_region_and_a_workgroup() {
        assert_eq!(
            Workgroup::parse("eu-west-1/my.work_group-1").unwrap(),
            Workgroup {
                region: "eu-west-1".to_string(),
                name: "my.work_group-1".to_string(),
            }
        );
        for wrong in [
            "",
            "us-east-1",
            "us-east-1/",
            "/lake",
            "evil.example/lake",
            "us-east-1/a b",
            "us-east-1/a/b",
        ] {
            assert!(Workgroup::parse(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_query_is_started_waited_for_and_read_as_arrow() {
        let (athena, script) = opened(vec![
            ok(json!({"QueryExecutionId": "q-1"})),
            state("QUEUED", true),
            state("RUNNING", true),
            state("SUCCEEDED", true),
            stream(),
        ]);
        let ran = athena.run("SELECT * FROM people").unwrap();
        assert_eq!(
            script.operations(),
            [
                "GetWorkGroup",
                "StartQueryExecution",
                "GetQueryExecution",
                "GetQueryExecution",
                "GetQueryExecution",
                "GetQueryResultStream",
            ]
        );
        let sent = script.sent.lock().unwrap();
        let start = &sent[1].1;
        assert_eq!(start["QueryString"], "SELECT * FROM people");
        assert_eq!(start["WorkGroup"], "lake");
        assert_eq!(start["ClientRequestToken"].as_str().unwrap().len(), 32);
        assert_eq!(sent[5].1, "q-1");

        assert_eq!(ran.schema.fields().len(), 2);
        assert_eq!(
            ran.batches.iter().map(RecordBatch::num_rows).sum::<usize>(),
            2
        );
        assert_eq!(ran.execution_id.as_deref(), Some("q-1"));
        assert_eq!(ran.usage.as_ref().unwrap()["DpuConsumedInMillis"], 1200);
    }

    #[test]
    fn a_run_says_the_region_workgroup_and_engine() {
        let (athena, _) = opened(vec![
            ok(json!({"QueryExecutionId": "q-1"})),
            state("SUCCEEDED", true),
            stream(),
        ]);
        let ran = athena.run("SELECT 1").unwrap();
        let described = ran.execution(athena.execution()).describe();
        assert_eq!(
            described,
            json!({
                "target": "athena",
                "engine": "athena",
                "version": "DuckDB",
                "region": "us-east-1",
                "workgroup": "lake",
                "execution_id": "q-1",
                "usage": {"DpuCount": 4.0, "DpuConsumedInMillis": 1200, "DataScannedInBytes": 2048},
            })
        );
    }

    #[test]
    fn a_workgroup_on_another_engine_is_refused_before_any_query() {
        let script = Script::of(vec![workgroup_on("Athena engine version 3")]);
        let error = Athena::on(lake(), Box::new(script.clone())).err().unwrap();
        assert!(
            error
                .to_string()
                .starts_with("Athena workgroup lake runs Athena engine version 3;"),
            "{error}"
        );
        assert_eq!(script.operations(), ["GetWorkGroup"]);
    }

    #[test]
    fn a_failed_query_gives_athenas_reason() {
        let (athena, _) = opened(vec![
            ok(json!({"QueryExecutionId": "q-1"})),
            ok(json!({"QueryExecution": {"Status": {
                "State": "FAILED",
                "StateChangeReason": "the short reason",
                "AthenaError": {"ErrorMessage": "Catalog Error: Table with name t does not exist!"},
            }}})),
        ]);
        let error = athena.run("SELECT * FROM t").unwrap_err();
        assert_eq!(
            error.to_string(),
            "Catalog Error: Table with name t does not exist!"
        );
    }

    #[test]
    fn a_refused_call_says_which_and_why() {
        let (athena, _) = opened(vec![Reply {
            status: 400,
            length: None,
            body: json!({
                "__type": "com.amazonaws.athena#InvalidRequestException",
                "Message": "WorkGroup lake is disabled",
            })
            .to_string()
            .into_bytes(),
        }]);
        let error = athena.run("SELECT 1").unwrap_err();
        assert_eq!(
            error.to_string(),
            "Athena refused StartQueryExecution (400 InvalidRequestException): WorkGroup lake is disabled"
        );
    }

    #[test]
    fn results_in_the_workgroups_own_bucket_are_not_read() {
        let (athena, script) = opened(vec![
            ok(json!({"QueryExecutionId": "q-1"})),
            state("SUCCEEDED", false),
        ]);
        let error = athena.run("SELECT 1").unwrap_err();
        assert!(
            error.to_string().contains("only Athena-managed results"),
            "{error}"
        );
        assert!(!script
            .operations()
            .contains(&"GetQueryResultStream".to_string()));
    }

    #[test]
    fn a_result_cut_short_is_an_error_not_a_shorter_result() {
        let mut cut = stream();
        cut.length = Some(cut.body.len() as u64 + 100);
        let (athena, _) = opened(vec![
            ok(json!({"QueryExecutionId": "q-1"})),
            state("SUCCEEDED", true),
            cut,
        ]);
        let error = athena.run("SELECT 1").unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("The result of q-1 stopped at "),
            "{error}"
        );
    }

    #[test]
    fn cancel_stops_the_query_being_waited_on_and_nothing_otherwise() {
        let (athena, script) = opened(vec![ok(Value::Null)]);
        athena.cancel().unwrap();
        assert_eq!(script.operations(), ["GetWorkGroup"]);

        *athena.running.lock().unwrap() = Some("q-9".to_string());
        athena.cancel().unwrap();
        let sent = script.sent.lock().unwrap();
        assert_eq!(sent[1].0, "StopQueryExecution");
        assert_eq!(sent[1].1["QueryExecutionId"], "q-9");
    }

    #[test]
    fn polling_gives_up_when_the_timeout_expires() {
        let (athena, script) = opened(vec![state("RUNNING", true), ok(Value::Null)]);
        let error = athena
            .finished_within("q-stuck", Duration::ZERO)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Athena query q-stuck did not finish"),
            "{error}"
        );
        let sent = script.sent.lock().unwrap();
        assert_eq!(sent.last().unwrap().0, "StopQueryExecution");
        assert_eq!(sent.last().unwrap().1["QueryExecutionId"], "q-stuck");
    }
}
