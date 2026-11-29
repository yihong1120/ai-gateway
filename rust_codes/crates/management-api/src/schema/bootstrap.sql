-- Derived from the gateway-owned examples.identity.models metadata.
DO $identity_bootstrap$
BEGIN
IF to_regclass(format('%I.%I',current_schema(),'features')) IS NULL THEN
CREATE TABLE features (
	id SERIAL NOT NULL,
	feature_name VARCHAR(50) NOT NULL,
	description TEXT,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	UNIQUE (feature_name)
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'group_info')) IS NULL THEN
CREATE TABLE group_info (
	id SERIAL NOT NULL,
	name VARCHAR(100) NOT NULL,
	uniform_number VARCHAR(8) NOT NULL,
	max_allowed_streams INTEGER NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	UNIQUE (uniform_number)
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'legal_documents')) IS NULL THEN
CREATE TABLE legal_documents (
	id SERIAL NOT NULL,
	type VARCHAR(30) NOT NULL,
	version VARCHAR(40) NOT NULL,
	locale VARCHAR(20) NOT NULL,
	title VARCHAR(160) NOT NULL,
	content TEXT NOT NULL,
	effective_at TIMESTAMP WITH TIME ZONE NOT NULL,
	is_active BOOLEAN NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT uq_legal_documents_type_version_locale UNIQUE (type, version, locale),
	CONSTRAINT chk_legal_documents_type CHECK (type IN ('terms', 'privacy', 'ai_terms'))
);
CREATE INDEX ix_legal_documents_effective_at ON legal_documents (effective_at);
CREATE INDEX ix_legal_documents_id ON legal_documents (id);
CREATE INDEX ix_legal_documents_is_active ON legal_documents (is_active);
CREATE INDEX ix_legal_documents_locale ON legal_documents (locale);
CREATE INDEX ix_legal_documents_type ON legal_documents (type);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'site_media_cleanup_jobs')) IS NULL THEN
CREATE TABLE site_media_cleanup_jobs (
	id BIGSERIAL NOT NULL,
	path VARCHAR(1024) NOT NULL,
	attempt_count INTEGER NOT NULL,
	last_error TEXT,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	completed_at TIMESTAMP WITH TIME ZONE,
	lease_token VARCHAR(36),
	lease_expires_at TIMESTAMP WITH TIME ZONE,
	PRIMARY KEY (id),
	UNIQUE (path)
);
CREATE INDEX idx_site_media_cleanup_jobs_pending ON site_media_cleanup_jobs (completed_at, lease_expires_at, id) WHERE completed_at IS NULL;
END IF;

IF to_regclass(format('%I.%I',current_schema(),'sites')) IS NULL THEN
CREATE TABLE sites (
	id SERIAL NOT NULL,
	name VARCHAR(80) NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	UNIQUE (name)
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'tenants')) IS NULL THEN
CREATE TABLE tenants (
	id UUID NOT NULL,
	name VARCHAR(160) NOT NULL,
	status VARCHAR(20) NOT NULL,
	description TEXT,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_tenants_status CHECK (status IN ('active', 'disabled')),
	UNIQUE (name)
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'deployments')) IS NULL THEN
CREATE TABLE deployments (
	id UUID NOT NULL,
	tenant_id UUID NOT NULL,
	api_base_url VARCHAR(2048) NOT NULL,
	config_revision INTEGER NOT NULL,
	status VARCHAR(20) NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_deployments_status CHECK (status IN ('active', 'revoked')),
	CONSTRAINT chk_deployments_config_revision CHECK (config_revision >= 1),
	CONSTRAINT uq_deployments_api_base_url UNIQUE (api_base_url),
	FOREIGN KEY(tenant_id) REFERENCES tenants (id) ON DELETE RESTRICT
);
CREATE INDEX idx_deployments_tenant ON deployments (tenant_id);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'group_features')) IS NULL THEN
CREATE TABLE group_features (
	group_id INTEGER NOT NULL,
	feature_id INTEGER NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
	PRIMARY KEY (group_id, feature_id),
	FOREIGN KEY(group_id) REFERENCES group_info (id) ON DELETE CASCADE,
	FOREIGN KEY(feature_id) REFERENCES features (id) ON DELETE CASCADE
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'site_groups')) IS NULL THEN
CREATE TABLE site_groups (
	site_id INTEGER NOT NULL,
	group_id INTEGER NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
	PRIMARY KEY (site_id, group_id),
	FOREIGN KEY(site_id) REFERENCES sites (id) ON DELETE CASCADE,
	FOREIGN KEY(group_id) REFERENCES group_info (id) ON DELETE CASCADE
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'stream_configs')) IS NULL THEN
CREATE TABLE stream_configs (
	id SERIAL NOT NULL,
	group_id INTEGER NOT NULL,
	site_id INTEGER NOT NULL,
	stream_name VARCHAR(80) NOT NULL,
	video_url VARCHAR(255) NOT NULL,
	model_key VARCHAR(80) NOT NULL,
	detect_no_safety_vest_or_helmet BOOLEAN NOT NULL,
	detect_near_machinery_or_vehicle BOOLEAN NOT NULL,
	detect_in_restricted_area BOOLEAN NOT NULL,
	detect_in_utility_pole_restricted_area BOOLEAN NOT NULL,
	detect_machinery_close_to_pole BOOLEAN NOT NULL,
	recognition_enabled BOOLEAN DEFAULT TRUE NOT NULL,
	expire_date TIMESTAMP WITH TIME ZONE,
	work_start_hour INTEGER NOT NULL,
	work_end_hour INTEGER NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT uq_sc_site_stream UNIQUE (site_id, stream_name),
	FOREIGN KEY(group_id) REFERENCES group_info (id) ON DELETE CASCADE,
	FOREIGN KEY(site_id) REFERENCES sites (id) ON DELETE CASCADE
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'users')) IS NULL THEN
CREATE TABLE users (
	id SERIAL NOT NULL,
	username VARCHAR(80) NOT NULL,
	password_hash VARCHAR(255) NOT NULL,
	role VARCHAR(20) NOT NULL,
	status VARCHAR(32) NOT NULL,
	email_verified_at TIMESTAMP WITH TIME ZONE,
	tenant_id UUID NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	group_id INTEGER,
	PRIMARY KEY (id),
	UNIQUE (username),
	FOREIGN KEY(tenant_id) REFERENCES tenants (id) ON DELETE RESTRICT,
	FOREIGN KEY(group_id) REFERENCES group_info (id) ON DELETE SET NULL
);
CREATE INDEX ix_users_id ON users (id);
CREATE INDEX ix_users_tenant_id ON users (tenant_id);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'deployment_enrollment_codes')) IS NULL THEN
CREATE TABLE deployment_enrollment_codes (
	id BIGSERIAL NOT NULL,
	public_id UUID NOT NULL,
	deployment_id UUID NOT NULL,
	code_verifier_hash VARCHAR(64) NOT NULL,
	expires_at TIMESTAMP WITH TIME ZONE NOT NULL,
	redeemed_at TIMESTAMP WITH TIME ZONE,
	revoked_at TIMESTAMP WITH TIME ZONE,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	created_by VARCHAR(160) NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_deployment_enrollment_codes_expiry CHECK (expires_at > created_at),
	CONSTRAINT uq_deployment_enrollment_codes_verifier UNIQUE (code_verifier_hash),
	FOREIGN KEY(deployment_id) REFERENCES deployments (id) ON DELETE RESTRICT
);
CREATE INDEX idx_deployment_enrollment_codes_deployment ON deployment_enrollment_codes (deployment_id);
CREATE UNIQUE INDEX uq_deployment_enrollment_codes_public_id ON deployment_enrollment_codes (public_id);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'fcm_device_tokens')) IS NULL THEN
CREATE TABLE fcm_device_tokens (
	id SERIAL NOT NULL,
	user_id INTEGER NOT NULL,
	device_token_encrypted TEXT NOT NULL,
	device_token_hash VARCHAR(64) NOT NULL,
	platform VARCHAR(20) NOT NULL,
	device_lang VARCHAR(20) NOT NULL,
	permission_status VARCHAR(20) NOT NULL,
	app_version VARCHAR(50),
	web_vapid_key_available BOOLEAN,
	web_service_worker_registered BOOLEAN,
	last_seen_at TIMESTAMP WITH TIME ZONE NOT NULL,
	last_success_at TIMESTAMP WITH TIME ZONE,
	last_failure_at TIMESTAMP WITH TIME ZONE,
	failure_reason TEXT,
	disabled_at TIMESTAMP WITH TIME ZONE,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT uq_fcm_device_tokens_token_hash UNIQUE (device_token_hash),
	CONSTRAINT chk_fcm_device_tokens_platform CHECK (platform IN ('android', 'ios', 'web', 'unknown')),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE
);
CREATE INDEX idx_fcm_device_tokens_user_active ON fcm_device_tokens (user_id, disabled_at);
CREATE INDEX idx_fcm_device_tokens_user_seen ON fcm_device_tokens (user_id, last_seen_at DESC);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'notifications')) IS NULL THEN
CREATE TABLE notifications (
	id SERIAL NOT NULL,
	user_id INTEGER NOT NULL,
	type VARCHAR(30) NOT NULL,
	title VARCHAR(120) NOT NULL,
	body TEXT NOT NULL,
	deep_link VARCHAR(255),
	is_read BOOLEAN NOT NULL,
	metadata JSON NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_notifications_type CHECK (type IN ('signature', 'violation', 'document', 'site_alert', 'system')),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE
);
CREATE INDEX idx_notifications_user_created_id ON notifications (user_id, created_at DESC, id DESC);
CREATE INDEX idx_notifications_user_read_created_id ON notifications (user_id, is_read, created_at DESC, id DESC);
CREATE INDEX idx_notifications_user_type_created_id ON notifications (user_id, type, created_at DESC, id DESC);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'site_notification_preferences')) IS NULL THEN
CREATE TABLE site_notification_preferences (
	user_id INTEGER NOT NULL,
	site_id INTEGER NOT NULL,
	is_enabled BOOLEAN NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (user_id, site_id),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE,
	FOREIGN KEY(site_id) REFERENCES sites (id) ON DELETE CASCADE
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'user_consents')) IS NULL THEN
CREATE TABLE user_consents (
	id SERIAL NOT NULL,
	user_id INTEGER NOT NULL,
	terms_version VARCHAR(40) NOT NULL,
	privacy_version VARCHAR(40) NOT NULL,
	ai_terms_version VARCHAR(40) NOT NULL,
	accepted_terms BOOLEAN NOT NULL,
	notification_consent BOOLEAN NOT NULL,
	ai_terms_accepted BOOLEAN NOT NULL,
	accepted_at TIMESTAMP WITH TIME ZONE NOT NULL,
	ai_terms_accepted_at TIMESTAMP WITH TIME ZONE,
	notification_consent_at TIMESTAMP WITH TIME ZONE,
	ip_address VARCHAR(45),
	user_agent VARCHAR(255),
	PRIMARY KEY (id),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE
);
CREATE INDEX ix_user_consents_accepted_at ON user_consents (accepted_at);
CREATE INDEX ix_user_consents_id ON user_consents (id);
CREATE INDEX ix_user_consents_user_id ON user_consents (user_id);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'user_identities')) IS NULL THEN
CREATE TABLE user_identities (
	id SERIAL NOT NULL,
	user_id INTEGER NOT NULL,
	provider VARCHAR(20) NOT NULL,
	provider_user_id VARCHAR(255) NOT NULL,
	email VARCHAR(255),
	email_verified BOOLEAN NOT NULL,
	display_name VARCHAR(255),
	raw_profile JSON,
	raw_email_is_private BOOLEAN NOT NULL,
	linked_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT uq_user_identities_provider_user_id UNIQUE (provider, provider_user_id),
	CONSTRAINT uq_user_identities_user_provider UNIQUE (user_id, provider),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE
);
CREATE INDEX ix_user_identities_id ON user_identities (id);
CREATE INDEX ix_user_identities_user_id ON user_identities (user_id);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'user_profiles')) IS NULL THEN
CREATE TABLE user_profiles (
	user_id INTEGER NOT NULL,
	family_name VARCHAR(50) NOT NULL,
	middle_name VARCHAR(50),
	given_name VARCHAR(50) NOT NULL,
	email VARCHAR(255) NOT NULL,
	mobile_number VARCHAR(20),
	created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP NOT NULL,
	updated_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (user_id),
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE,
	UNIQUE (email),
	UNIQUE (mobile_number)
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'user_sites')) IS NULL THEN
CREATE TABLE user_sites (
	user_id INTEGER NOT NULL,
	site_id INTEGER NOT NULL,
	PRIMARY KEY (user_id, site_id),
	FOREIGN KEY(user_id) REFERENCES users (id),
	FOREIGN KEY(site_id) REFERENCES sites (id)
);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'violations')) IS NULL THEN
CREATE TABLE violations (
	id SERIAL NOT NULL,
	stream_name VARCHAR(80) NOT NULL,
	detection_time TIMESTAMP WITH TIME ZONE NOT NULL,
	image_path VARCHAR(255) NOT NULL,
	detections_json TEXT,
	cone_polygon_json TEXT,
	pole_polygon_json TEXT,
	warnings_json TEXT,
	stream_config_id INTEGER,
	violation_type_codes JSON NOT NULL,
	is_flagged BOOLEAN NOT NULL,
	flag_reason VARCHAR(120),
	flagged_by INTEGER,
	flagged_at TIMESTAMP WITH TIME ZONE,
	review_status VARCHAR(20),
	review_note TEXT,
	reviewed_by INTEGER,
	reviewed_at TIMESTAMP WITH TIME ZONE,
	created_at TIMESTAMP WITH TIME ZONE,
	site VARCHAR(80) NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_vio_review_status CHECK (review_status IN ('pending', 'resolved', 'dismissed')),
	FOREIGN KEY(stream_config_id) REFERENCES stream_configs (id) ON DELETE SET NULL,
	FOREIGN KEY(flagged_by) REFERENCES users (id) ON DELETE SET NULL,
	FOREIGN KEY(reviewed_by) REFERENCES users (id) ON DELETE SET NULL,
	FOREIGN KEY(site) REFERENCES sites (name) ON DELETE CASCADE
);
CREATE INDEX idx_vio_flagged_status ON violations (is_flagged, review_status);
CREATE INDEX idx_vio_reviewed_at ON violations (reviewed_at);
CREATE INDEX idx_vio_site_detection_id ON violations (site, detection_time DESC, id DESC);
CREATE INDEX idx_vio_stream_config_detection_id ON violations (stream_config_id, detection_time DESC, id DESC);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'deployment_enrollment_code_audit_logs')) IS NULL THEN
CREATE TABLE deployment_enrollment_code_audit_logs (
	id BIGSERIAL NOT NULL,
	enrollment_code_id BIGINT NOT NULL,
	deployment_id UUID NOT NULL,
	tenant_id UUID NOT NULL,
	actor_user_id INTEGER,
	action VARCHAR(20) NOT NULL,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_deployment_enrollment_code_audit_action CHECK (action IN ('created', 'revoked')),
	FOREIGN KEY(enrollment_code_id) REFERENCES deployment_enrollment_codes (id) ON DELETE RESTRICT,
	FOREIGN KEY(deployment_id) REFERENCES deployments (id) ON DELETE RESTRICT,
	FOREIGN KEY(tenant_id) REFERENCES tenants (id) ON DELETE RESTRICT,
	FOREIGN KEY(actor_user_id) REFERENCES users (id) ON DELETE SET NULL
);
CREATE INDEX idx_deployment_enrollment_code_audit_code ON deployment_enrollment_code_audit_logs (enrollment_code_id, created_at DESC);
CREATE INDEX idx_deployment_enrollment_code_audit_deployment ON deployment_enrollment_code_audit_logs (deployment_id, created_at DESC);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'violation_feedback')) IS NULL THEN
CREATE TABLE violation_feedback (
	id SERIAL NOT NULL,
	violation_id INTEGER NOT NULL,
	user_id INTEGER,
	anonymous_id VARCHAR(80),
	target_detection_id VARCHAR(120),
	feedback_type VARCHAR(30) NOT NULL,
	original_label VARCHAR(120),
	corrected_label VARCHAR(120),
	original_bbox JSON,
	corrected_bbox JSON,
	model_version VARCHAR(120),
	confidence FLOAT,
	note TEXT,
	status VARCHAR(20) NOT NULL,
	reviewer_id INTEGER,
	reviewed_at TIMESTAMP WITH TIME ZONE,
	created_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_vf_feedback_type CHECK (feedback_type IN ('false_positive', 'false_negative', 'wrong_class', 'bad_bbox')),
	CONSTRAINT chk_vf_status CHECK (status IN ('pending', 'reviewed', 'accepted', 'rejected')),
	FOREIGN KEY(violation_id) REFERENCES violations (id) ON DELETE CASCADE,
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE SET NULL,
	FOREIGN KEY(reviewer_id) REFERENCES users (id) ON DELETE SET NULL
);
CREATE INDEX idx_vf_status_created ON violation_feedback (status, created_at);
CREATE INDEX idx_vf_type_status ON violation_feedback (feedback_type, status);
CREATE INDEX idx_vf_user_created ON violation_feedback (user_id, created_at);
CREATE INDEX idx_vf_violation_created ON violation_feedback (violation_id, created_at);
END IF;

IF to_regclass(format('%I.%I',current_schema(),'violation_review_audit_logs')) IS NULL THEN
CREATE TABLE violation_review_audit_logs (
	id SERIAL NOT NULL,
	violation_id INTEGER NOT NULL,
	action VARCHAR(40) NOT NULL,
	old_status VARCHAR(20),
	new_status VARCHAR(20) NOT NULL,
	review_note TEXT,
	flagged_reason VARCHAR(120),
	reviewed_by INTEGER,
	reviewed_at TIMESTAMP WITH TIME ZONE NOT NULL,
	PRIMARY KEY (id),
	CONSTRAINT chk_vral_new_status CHECK (new_status IN ('pending', 'resolved', 'dismissed')),
	FOREIGN KEY(violation_id) REFERENCES violations (id) ON DELETE CASCADE,
	FOREIGN KEY(reviewed_by) REFERENCES users (id) ON DELETE SET NULL
);
CREATE INDEX idx_vral_action_time ON violation_review_audit_logs (action, reviewed_at);
CREATE INDEX idx_vral_reviewer_time ON violation_review_audit_logs (reviewed_by, reviewed_at);
CREATE INDEX idx_vral_violation_time ON violation_review_audit_logs (violation_id, reviewed_at);
END IF;
END
$identity_bootstrap$;
