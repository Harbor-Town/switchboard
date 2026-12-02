-- The last six characters of a token's secret, kept so its holder can tell which token a row is: "the one ending
-- a1b2c3". The hash is still what signs anyone in. Six of the secret's 64 hex characters leave 232 random bits unknown.
-- NULL for a token made before this.
ALTER TABLE token ADD COLUMN last_six text CONSTRAINT token_last_six_check CHECK (last_six ~ '^[0-9a-f]{6}$');
