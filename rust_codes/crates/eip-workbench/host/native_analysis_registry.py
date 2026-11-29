"""Bind paid result reservations to the already-authorized workflow scope and key."""

import asyncio
import json
import logging

from examples.official_document_workflow.domain.documents import (
    CloudRateLimited,
    ProcessingError,
)
from examples.official_document_workflow.infrastructure.storage.analysis_results import (
    AnalysisResults,
)
from examples.official_document_workflow.runtime import current_resources
from examples.shared.runtime.concurrency import ModelNotStarted
from examples.shared.runtime.io import run_sync
from native_pending import connection


class Registry:
    def __init__(self, original, store):
        self.original, self.store = original, store

    def __getattr__(self, name):
        return getattr(self.original, name)

    def record_use(self, key, owner, job):
        return self.store.analysis_use(self.scope, key, owner or "", job or "")

    async def aget_or_compute(self, key, factory, validate=None, *, replay_safe=False):
        if replay_safe:
            return await self.original.aget_or_compute(
                key, factory, validate=validate, replay_safe=True
            )
        try:
            claim = await self.store.analysis_reserve(self.scope, key)
        except ValueError as exc:
            raise ProcessingError(str(exc)) from exc
        if claim.ready is not None:
            value = json.loads(claim.ready)
            try:
                if validate is not None:
                    await run_sync(validate, value)
            except Exception as error:
                raise ProcessingError(
                    "既有公文判讀紀錄未通過驗證，需人工核對；未重新付費判讀。"
                ) from error
            return value

        async def produce():
            try:
                value = await factory()
                if validate is not None:
                    await run_sync(validate, value)
            except (CloudRateLimited, ModelNotStarted):
                try:
                    await claim.finish()
                except Exception:
                    logging.getLogger(__name__).warning("公文判讀未啟動；收條待核對。")
                raise
            try:
                await claim.finish(
                    json.dumps(value, ensure_ascii=False, allow_nan=False)
                )
            except Exception:
                logging.getLogger(__name__).warning("公文判讀已完成；收條待核對。")
            return value

        producer = asyncio.create_task(produce())
        try:
            return await asyncio.shield(producer)
        except asyncio.CancelledError:
            while not producer.done():
                try:
                    await asyncio.shield(producer)
                except asyncio.CancelledError:
                    continue
                except Exception:
                    break
            if not producer.cancelled():
                producer.exception()
            raise
        finally:
            claim.release()


def bind(original, engine):
    if type(original) is not AnalysisResults or not hasattr(
        engine, "DocumentRepository"
    ):
        return original
    try:
        resources = current_resources()
    except RuntimeError:
        return original
    store = original.store
    if getattr(resources, "_store", None) is not store:
        return original
    return Registry(
        original,
        connection(
            engine.DocumentRepository,
            store.dsn,
            store.schema,
            str(resources.settings.key),
        ),
    )
