CREATE TABLE account_action_tokens (
	token_hash VARCHAR(64) NOT NULL,
	user_id INTEGER NOT NULL,
	purpose VARCHAR(24) NOT NULL,
	email VARCHAR(255) NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	expires_at TIMESTAMP WITH TIME ZONE NOT NULL,
	consumed_at TIMESTAMP WITH TIME ZONE,
	delivery VARCHAR(16) NOT NULL,
	revocation_pending BOOLEAN DEFAULT FALSE NOT NULL,
	PRIMARY KEY (token_hash),
	CHECK (purpose IN ('verify_email','reset_password')),
	CHECK (delivery IN ('prepared','sent','rejected','unknown')),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX account_action_tokens_active ON account_action_tokens (user_id, purpose) WHERE consumed_at IS NULL;
CREATE INDEX account_action_tokens_expiry ON account_action_tokens (expires_at);
CREATE INDEX account_action_tokens_revocations ON account_action_tokens (created_at) WHERE revocation_pending;
