CREATE TABLE mcp_grants (
    owner TEXT NOT NULL,client TEXT NOT NULL,enabled BOOLEAN NOT NULL,
    revision TEXT NOT NULL,updated DOUBLE PRECISION NOT NULL,PRIMARY KEY(owner,client));
CREATE TABLE mcp_workspaces (
    id TEXT PRIMARY KEY,owner TEXT NOT NULL,subject TEXT NOT NULL,client TEXT NOT NULL,
    grant_revision TEXT NOT NULL,snapshot TEXT NOT NULL,expires DOUBLE PRECISION NOT NULL);
CREATE INDEX mcp_workspaces_owner ON mcp_workspaces(owner,expires);
CREATE TABLE mcp_operations (
    id TEXT PRIMARY KEY,owner TEXT NOT NULL,client TEXT NOT NULL,workspace TEXT NOT NULL,
    request_id TEXT NOT NULL,digest TEXT NOT NULL,payload TEXT NOT NULL,
    web_job TEXT,created DOUBLE PRECISION NOT NULL,UNIQUE(owner,client,request_id));
CREATE TABLE mcp_request_limits (
    owner TEXT PRIMARY KEY,window_start BIGINT NOT NULL,attempts INTEGER NOT NULL);
