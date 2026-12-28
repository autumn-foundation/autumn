-- CRM contact fixture for import_bad_rows_profile.rs.
-- {CONTACTS} contacts on {CONTACTS} / 50 accounts, as `autumn generate scaffold`
-- writes the table: a unique e-mail address, a foreign key and a CHECK.
DROP TABLE IF EXISTS imp_contacts, imp_members, imp_leads, imp_accounts CASCADE;
DROP TABLE IF EXISTS autumn_repository_commit_hooks CASCADE;
CREATE TABLE imp_accounts (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    imp_member_count BIGINT NOT NULL DEFAULT 0
);
INSERT INTO imp_accounts (name)
SELECT 'Account ' || g FROM generate_series(1, {CONTACTS} / 50) AS g;

CREATE TABLE imp_contacts (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES imp_accounts (id),
    email TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    phone TEXT NULL,
    score BIGINT NOT NULL CHECK (score >= 0)
);
SELECT setseed(0.42);
-- Account k has about 1/sqrt(k) of the contacts. 60% have no phone number.
-- E-mail addresses are not in insert order, as in production.
INSERT INTO imp_contacts (account_id, email, name, phone, score)
SELECT 1 + floor(power(r1, 2) * {CONTACTS} / 50)::bigint,
       left(md5(g::text), 10) || '.' || g || '@example.com',
       'Contact ' || g,
       CASE WHEN r2 < 0.6 THEN NULL ELSE '+1555' || lpad(floor(r2 * 10000000)::text, 7, '0') END,
       floor(power(r3, 3) * 1000)::bigint
FROM (
    SELECT g, random() AS r1, random() AS r2, random() AS r3
    FROM generate_series(1, {CONTACTS}) AS g
) s;
CREATE INDEX idx_imp_contacts_account_id ON imp_contacts (account_id);

-- The same table with a counter cache on the account (`imp_members`), and with
-- durable commit hooks (`imp_leads`), for the cost of one call.
CREATE TABLE imp_members (LIKE imp_contacts INCLUDING ALL);
CREATE SEQUENCE imp_members_id_seq OWNED BY imp_members.id;
ALTER TABLE imp_members ALTER id SET DEFAULT nextval('imp_members_id_seq');
ALTER TABLE imp_members ADD FOREIGN KEY (account_id) REFERENCES imp_accounts (id);
CREATE TABLE imp_leads (LIKE imp_contacts INCLUDING ALL);
CREATE SEQUENCE imp_leads_id_seq OWNED BY imp_leads.id;
ALTER TABLE imp_leads ALTER id SET DEFAULT nextval('imp_leads_id_seq');
ALTER TABLE imp_leads ADD FOREIGN KEY (account_id) REFERENCES imp_accounts (id);
INSERT INTO imp_members (account_id, email, name, phone, score)
SELECT account_id, email, name, phone, score FROM imp_contacts WHERE id <= 50000 ORDER BY id;
INSERT INTO imp_leads (account_id, email, name, phone, score)
SELECT account_id, email, name, phone, score FROM imp_contacts WHERE id <= 50000 ORDER BY id;
UPDATE imp_accounts a SET imp_member_count = m.n
FROM (SELECT account_id, COUNT(*) AS n FROM imp_members GROUP BY account_id) m
WHERE m.account_id = a.id;

VACUUM (ANALYZE) imp_accounts, imp_contacts, imp_members, imp_leads;
-- Edits since the last vacuum: 5% dead tuples.
UPDATE imp_contacts SET score = score + 1 WHERE id % 20 = 7;
