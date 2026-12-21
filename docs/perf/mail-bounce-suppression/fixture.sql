-- Bounce/complaint suppression list of a multi-year SaaS, plus one send's
-- recipient list.
--
-- psql -v total=<suppressed addresses> -v batch=<recipients> -f fixture.sql
--
-- mail_suppressions: :total canonical (lowercased, bare) addresses, the form
-- PgSuppressionStore::suppress writes. Reasons: hard_bounce 85%, complaint 12%,
-- manual 3%. Domains skewed the way consumer + B2B lists are: a few webmail
-- domains hold most addresses, a long tail of company domains the rest.
--
-- recipients(ord, address): the `to` list of one Mailer::send, in order.
-- 3% are on the suppression list (a hard-bounce + complaint rate for an old,
-- high-volume list), 97% never bounced. 1% of the list repeats an earlier
-- address (a list built from two segments). Addresses are written as the app
-- passes them: 20% carry a display name and 10% mixed case, which the store
-- canonicalizes before it queries.
SELECT setseed(0.4127);

CREATE OR REPLACE FUNCTION ledger_domain(r double precision) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
  SELECT CASE
    WHEN r < 0.30 THEN 'gmail.com'
    WHEN r < 0.40 THEN 'yahoo.com'
    WHEN r < 0.50 THEN 'outlook.com'
    WHEN r < 0.55 THEN 'hotmail.com'
    WHEN r < 0.58 THEN 'icloud.com'
    ELSE 'corp' || (floor((r - 0.58) * 20000))::int || '.example'
  END
$$;

TRUNCATE mail_suppressions;
INSERT INTO mail_suppressions (address, reason, suppressed_at)
SELECT 'bounced.' || md5(i::text || 'b') || '.' || i || '@' || ledger_domain(random()),
       CASE WHEN r < 0.85 THEN 'hard_bounce' WHEN r < 0.97 THEN 'complaint' ELSE 'manual' END,
       now() - (random() * interval '1500 days')
FROM (SELECT i, random() AS r FROM generate_series(1, :total) AS i) s;

DROP TABLE IF EXISTS recipients;
CREATE TABLE recipients (ord int PRIMARY KEY, address text NOT NULL, canonical text NOT NULL);

CREATE TEMP TABLE numbered AS
  SELECT row_number() OVER (ORDER BY address) AS rn, address FROM mail_suppressions;
CREATE INDEX ON numbered (rn);

WITH picks AS (
  SELECT n, random() AS r, random() AS shape,
         1 + floor(random() * :total)::bigint AS pick, random() AS d
  FROM generate_series(1, :batch) AS n
), base AS (
  SELECT p.n, p.shape,
         CASE WHEN p.r < 0.03 THEN s.address
              ELSE 'reader.' || md5(p.n::text || 'r') || '.' || p.n || '@' || ledger_domain(p.d)
         END AS canonical
  FROM picks p LEFT JOIN numbered s ON s.rn = p.pick
)
INSERT INTO recipients (ord, address, canonical)
SELECT n,
       CASE WHEN shape < 0.20 THEN 'Reader ' || n || ' <' || canonical || '>'
            WHEN shape < 0.30 THEN upper(left(canonical, 1)) || substr(canonical, 2)
            ELSE canonical END,
       canonical
FROM base;

-- 1% of the list repeats an earlier recipient.
UPDATE recipients r SET address = p.address, canonical = p.canonical
FROM recipients p
WHERE r.ord % 100 = 50 AND p.ord = r.ord - 37;

VACUUM ANALYZE mail_suppressions;
VACUUM ANALYZE recipients;
SELECT count(*) AS suppressions,
       pg_size_pretty(pg_total_relation_size('mail_suppressions')) AS size
FROM mail_suppressions;
SELECT count(*) AS recipients,
       count(*) FILTER (WHERE EXISTS (SELECT 1 FROM mail_suppressions s WHERE s.address = canonical)) AS suppressed,
       count(DISTINCT canonical) AS distinct_addresses
FROM recipients;
