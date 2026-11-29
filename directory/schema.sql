CREATE TABLE IF NOT EXISTS accounts (
    username TEXT PRIMARY KEY,
    key TEXT NOT NULL UNIQUE,
    issued INTEGER NOT NULL,
    payload TEXT NOT NULL,
    signature TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rooms (
    token TEXT PRIMARY KEY,
    ciphertext TEXT NOT NULL,
    expires INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS rooms_expiration ON rooms(expires);
