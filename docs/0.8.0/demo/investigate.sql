WITH raw AS (
  SELECT unnest(Records) AS e FROM read_json_auto('events.json.gz', timestampformat='none')
), events AS (
  SELECT e.eventID AS id, e.requestParameters.functionName AS fn,
         e.eventTime::TIMESTAMPTZ AS ts, e.errorCode AS error_code
  FROM raw
  WHERE e.eventSource = 'lambda.amazonaws.com'
    AND e.eventName = 'UpdateFunctionConfiguration'
)
SELECT r.release_id, r.function_name, e.id, e.ts AT TIME ZONE 'UTC' AS time_utc, e.error_code
FROM read_csv_auto('releases.csv') r
JOIN events e ON e.fn = r.function_name
 AND e.ts >= r.start_utc::TIMESTAMPTZ AND e.ts < r.end_utc::TIMESTAMPTZ
WHERE e.error_code IS NOT NULL
ORDER BY time_utc;
