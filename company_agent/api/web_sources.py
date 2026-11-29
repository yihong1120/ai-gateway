"""Bounded previews from the owned job's saved public research receipts."""
from __future__ import annotations

from urllib.parse import quote
from urllib.parse import urlsplit

from company_agent.services.research.web import public_url

PREVIEW_LENGTH = 360
MAX_SOURCES = 128
RECEIPT_BY_KIND = {'search_snippet': 'search_web', 'page_extract': 'fetch_url'}


def compact_text(value, limit):
    return ' '.join(value.split())[:limit] if isinstance(value, str) else ''


def web_source_previews(store, owner, key):
    """Return preview metadata only, using exact URLs from the job result."""
    with store.db() as db:
        row = db.execute(
            """SELECT j.id, j.result::jsonb->'web_sources'
            FROM web_jobs w LEFT JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner
            WHERE w.id=%s AND w.owner=%s AND w.kind='company'""",
            (key, owner),
        ).fetchone()
        if row is None:
            return None
        engine_job, metadata = row
        if not isinstance(metadata, list):
            return []
        sources = {}
        for item in metadata:
            if not isinstance(item, dict):
                continue
            try:
                url = public_url(item.get('url'))
            except ValueError:
                continue
            if len(url) > 2048 or url in sources:
                continue
            kind = item.get('kind')
            title = item.get('title')
            sources[url] = {
                'url': quote(url, safe=':/?=&%#@+~'),
                'title': (compact_text(title, 300) if title != url else '') or urlsplit(url).hostname or '',
                'kind': kind if isinstance(kind, str) and kind in RECEIPT_BY_KIND else '',
                'retrieved_at': compact_text(item.get('retrieved_at'), 64),
                'preview': '',
            }
            if len(sources) == MAX_SOURCES:
                break
        if not sources:
            return []

        # Project at most one excerpt per requested URL and receipt type on the
        # server. Never fetch full tool responses or other job data into the API.
        excerpts = db.execute(
            """SELECT DISTINCT ON (requested.url) requested.url,
                left(item->>'content', %s)
            FROM tool_receipts r
            CROSS JOIN LATERAL jsonb_array_elements(
                CASE WHEN jsonb_typeof(r.result::jsonb->'results')='array'
                THEN r.result::jsonb->'results' ELSE '[]'::jsonb END
            ) AS item
            JOIN unnest(%s::text[], %s::text[], %s::text[]) AS requested(url, receipt, retrieved_at)
                ON requested.url=item->>'url' AND requested.receipt=r.name
            WHERE r.owner=%s AND r.job=%s AND r.name IN ('search_web', 'fetch_url')
                AND jsonb_typeof(item->'content')='string'
                AND btrim(item->>'content')<>''
            ORDER BY requested.url, (item->>'retrieved_at'=requested.retrieved_at) DESC NULLS LAST,
                item->>'retrieved_at' DESC NULLS LAST, r.call_id DESC""",
            (
                PREVIEW_LENGTH * 2, list(sources),
                [RECEIPT_BY_KIND.get(source['kind']) for source in sources.values()],
                [source['retrieved_at'] for source in sources.values()], owner, engine_job,
            ),
        ).fetchall()
        for url, content in excerpts:
            sources[url]['preview'] = compact_text(content, PREVIEW_LENGTH)
    return list(sources.values())
