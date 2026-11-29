CREATE TABLE IF NOT EXISTS rust_agent_parallel_v1 (
    owner text NOT NULL,
    job text NOT NULL REFERENCES rust_agent_chat_v1(job) ON DELETE CASCADE,
    parent integer NOT NULL CHECK(parent > 0),
    ordinal integer NOT NULL CHECK(ordinal >= 0),
    step integer NOT NULL CHECK(step > parent),
    status text NOT NULL CHECK(status IN ('in_flight', 'failed', 'returned')),
    body bytea,
    PRIMARY KEY(job, parent, ordinal),
    UNIQUE(job, step),
    CHECK((status='returned') = (body IS NOT NULL))
)
