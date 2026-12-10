-- %% [markdown]
-- # A leaked key
--
-- One week of CloudTrail from one account, `data/cloudtrail.json.gz`. Each cell reads
-- the log on its own, so the notebook runs under `--restricted`, where every
-- statement must be one SELECT.

-- %% name=who
-- Who did how much, from where, and how often were they refused?
WITH events AS (
  SELECT
    r.eventName AS event_name,
    -- Epoch, so a day means the same day in every time zone.
    make_timestamp(epoch_us(r.eventTime)) AS event_time,
    r.eventSource AS service,
    r.sourceIPAddress AS ip,
    r.userIdentity.userName AS user_name,
    r.errorCode AS error_code,
    r.readOnly AS read_only,
    r.requestParameters AS params
  FROM (SELECT unnest(Records) AS r FROM 'data/cloudtrail.json.gz')
)
SELECT
  user_name,
  ip,
  count(*) AS events,
  count(error_code) AS denied,
  min(event_time) AS first_seen,
  max(event_time) AS last_seen
FROM events
GROUP BY user_name, ip
ORDER BY denied DESC, events DESC

-- %% name=outside_hours
-- The build key's address on working days, against everything else it did.
WITH events AS (
  SELECT
    r.eventName AS event_name,
    -- Epoch, so a day means the same day in every time zone.
    make_timestamp(epoch_us(r.eventTime)) AS event_time,
    r.eventSource AS service,
    r.sourceIPAddress AS ip,
    r.userIdentity.userName AS user_name,
    r.errorCode AS error_code,
    r.readOnly AS read_only,
    r.requestParameters AS params
  FROM (SELECT unnest(Records) AS r FROM 'data/cloudtrail.json.gz')
)
SELECT
  ip,
  count(*) AS events,
  count(*) FILTER (hour(event_time) NOT BETWEEN 8 AND 19) AS outside_hours,
  count(DISTINCT event_name) AS distinct_calls
FROM events
WHERE user_name = 'ci-deploy'
GROUP BY ip
ORDER BY events DESC

-- %% name=changes
-- Every change to who can do what, in order.
WITH events AS (
  SELECT
    r.eventName AS event_name,
    -- Epoch, so a day means the same day in every time zone.
    make_timestamp(epoch_us(r.eventTime)) AS event_time,
    r.eventSource AS service,
    r.sourceIPAddress AS ip,
    r.userIdentity.userName AS user_name,
    r.errorCode AS error_code,
    r.readOnly AS read_only,
    r.requestParameters AS params
  FROM (SELECT unnest(Records) AS r FROM 'data/cloudtrail.json.gz')
)
SELECT
  event_time,
  user_name,
  ip,
  event_name,
  params.userName AS target_user,
  params.policyArn AS policy,
  error_code
FROM events
WHERE service = 'iam.amazonaws.com' AND NOT read_only AND error_code IS NULL
ORDER BY event_time

-- %% name=new_user
-- What the user that was created went on to do.
WITH events AS (
  SELECT
    r.eventName AS event_name,
    -- Epoch, so a day means the same day in every time zone.
    make_timestamp(epoch_us(r.eventTime)) AS event_time,
    r.eventSource AS service,
    r.sourceIPAddress AS ip,
    r.userIdentity.userName AS user_name,
    r.errorCode AS error_code,
    r.readOnly AS read_only,
    r.requestParameters AS params
  FROM (SELECT unnest(Records) AS r FROM 'data/cloudtrail.json.gz')
)
SELECT
  event_name,
  params.bucketName AS bucket,
  error_code,
  count(*) AS events,
  min(event_time) AS first_seen,
  max(event_time) AS last_seen
FROM events
WHERE user_name = 'svc-backup'
GROUP BY ALL
ORDER BY first_seen

-- %% name=timeline
-- Everything from the two addresses, in order. Long: read it with --limit.
WITH events AS (
  SELECT
    r.eventName AS event_name,
    -- Epoch, so a day means the same day in every time zone.
    make_timestamp(epoch_us(r.eventTime)) AS event_time,
    r.eventSource AS service,
    r.sourceIPAddress AS ip,
    r.userIdentity.userName AS user_name,
    r.errorCode AS error_code,
    r.readOnly AS read_only,
    r.requestParameters AS params
  FROM (SELECT unnest(Records) AS r FROM 'data/cloudtrail.json.gz')
)
SELECT event_time, ip, user_name, event_name, error_code
FROM events
WHERE ip IN ('203.0.113.77', '203.0.113.78')
ORDER BY event_time

-- %% [markdown]
-- ## Finding
--
-- The build key `ci-deploy` leaked. On 5 March at 02:14 it appeared at `203.0.113.77`,
-- created `svc-backup` with `AdministratorAccess` and a key, and that user read 240
-- objects from `customer-exports` (cells 2, 4 and 5). The log shows the reads, not what
-- was in the objects or where they went.
