ALTER TABLE sites ADD COLUMN recipient_revision bigint NOT NULL DEFAULT 1, ADD COLUMN created_at timestamptz DEFAULT now(),ADD COLUMN updated_at timestamptz DEFAULT now();
CREATE TABLE user_sites(user_id int REFERENCES users ON DELETE CASCADE,site_id int REFERENCES sites ON DELETE CASCADE, PRIMARY KEY(user_id,site_id));
CREATE TABLE site_notification_preferences(user_id int REFERENCES users ON DELETE CASCADE, site_id int REFERENCES sites ON DELETE CASCADE,is_enabled bool NOT NULL,updated_at timestamptz NOT NULL,PRIMARY KEY(user_id,site_id));
ALTER TABLE site_groups DROP CONSTRAINT site_groups_site_id_fkey, ADD CONSTRAINT site_groups_site_id_fkey FOREIGN KEY(site_id) REFERENCES sites ON DELETE CASCADE;
CREATE TABLE violations(id serial PRIMARY KEY,site text REFERENCES sites(name) ON DELETE CASCADE,image_path text);
CREATE TABLE site_media_cleanup_jobs(id bigserial PRIMARY KEY,path text UNIQUE,attempt_count int NOT NULL,last_error text,created_at timestamptz,completed_at timestamptz,lease_token text,lease_expires_at timestamptz);
