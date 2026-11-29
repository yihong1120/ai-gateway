# Deployment registry

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

The router is mounted by `examples.db_management.app:app` under `/deployment-registry`.

- `router.py` handles enrolment code exchange and requests for deployment documents.
- `schemas.py` defines HTTP requests and responses.
- `service.py` manages deployment and tenant state, coordinates operations and signs registry documents.
- `enrollments.py` validates enrolment codes, rate-limits requests and redeems codes atomically.

Redis counters use the shared atomic implementation. There is no separate signing adapter or private copy of the Lua scripts.

The service uses the application's authentication models, database sessions and Redis dependencies, with one application and ORM registry. Configuration and start-up instructions are in the [service overview](../../README.md).
