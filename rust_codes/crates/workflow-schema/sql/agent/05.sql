ALTER TABLE nas_bindings ADD COLUMN binding_id TEXT;
UPDATE nas_bindings SET binding_id=revision;
ALTER TABLE nas_bindings ALTER COLUMN binding_id SET NOT NULL;
ALTER TABLE nas_bindings DROP CONSTRAINT nas_bindings_pkey;
ALTER TABLE nas_bindings ADD PRIMARY KEY(owner,binding_id);
CREATE UNIQUE INDEX nas_bindings_owner_revision ON nas_bindings(owner,revision);
