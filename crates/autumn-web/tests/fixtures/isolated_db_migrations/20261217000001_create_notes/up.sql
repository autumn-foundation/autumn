CREATE TABLE notes (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts (id),
    body TEXT NOT NULL
);
