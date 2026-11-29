CREATE TABLE IF NOT EXISTS directory_users (
    username TEXT PRIMARY KEY,
    publicKey TEXT NOT NULL,
    endpointHint TEXT,
    updatedAt INTEGER NOT NULL,
    signedAt INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS directory_invites (
    keyword TEXT PRIMARY KEY,
    roomTag TEXT NOT NULL,
    encryptedInvite TEXT NOT NULL,
    createdAt INTEGER NOT NULL,
    expiresAt INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS directory_invites_expiration ON directory_invites(expiresAt);
