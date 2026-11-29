CREATE TABLE public."user"(id TEXT PRIMARY KEY, role TEXT, oauth JSONB);
INSERT INTO public."user" VALUES('owner','user','{"oidc":{"sub":"subject"}}');
INSERT INTO eip.accounts(owner,identity,generation,enabled,secret,next_run)
VALUES('owner','17','saved',true,'fixture',0);
INSERT INTO jobs(id,owner,status,result,created)
VALUES('6d295979-16fd-48b1-8483-78c42726e2c2','owner','running','{}',0);
INSERT INTO model_attempts VALUES('6d295979-16fd-48b1-8483-78c42726e2c2',1);
INSERT INTO mcp_grants VALUES('owner','client',true,'r',extract(epoch FROM clock_timestamp()));
-- The signed-in user's initial interactive workspace has expired while the approved job was queued.
INSERT INTO mcp_workspaces VALUES('space','owner','subject','client','r','{"eip_generation":"saved","nas_revisions":[]}',0);
INSERT INTO mcp_operations VALUES('approval','owner','client','space','request','digest','{"instruction":"review"}','6d295979-16fd-48b1-8483-78c42726e2c2',0);
INSERT INTO web_jobs(id,engine_job,owner,subject,chat,kind,status,request_id,request_hash,payload,progress,created)
VALUES('6d295979-16fd-48b1-8483-78c42726e2c2','6d295979-16fd-48b1-8483-78c42726e2c2','owner','subject','mcp:client','mcp_analysis','running','approval','digest',
       '{"instruction":"review","operation":"mcp_analysis","workspace":"space","mcp_client":"client","eip_binding_revision":"saved","nas_binding_revisions":[]}', '',0);
