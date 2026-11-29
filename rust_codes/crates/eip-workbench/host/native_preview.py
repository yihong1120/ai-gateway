"""Map WebUI's journal and semantic source fingerprints onto the Rust preview verifier."""

import json


def install(module):
    from examples.official_document_workflow.infrastructure.eip import (
        calendar_csv,
        calendar_reconciliation,
        calendar_sync,
    )

    def aliases(journal, user, line):
        return [
            journal.key(user, {"import": version})
            for version in module.alias_versions(line)
        ]

    def verified(rows, staged, user, journal):
        if len(rows) != len(staged):
            raise ValueError("EIP 解析筆數與 CSV 不符，已停止匯入。")

        def clocks(row):
            return tuple(calendar_csv.canonical_time(row, k) for k in ("Start", "End"))

        candidates = []
        previous = []
        for row, remote in zip(rows, staged):
            source = row.get("_source_interval")
            line, old = module.calendar_candidate(
                json.dumps(row, ensure_ascii=False),
                ["" if x is None else str(x) for x in remote],
                user,
                clocks(row) if row["All day event"] == "假" else ("", ""),
                clocks(source) if source else None,
            )
            if old:
                previous.extend(aliases(journal, user, old))
            choices = aliases(journal, user, line)
            facts = calendar_sync.stable_event_facts(
                calendar_reconciliation.incoming_snapshot(line.split(","))
            )
            if facts is not None:
                choices.append(journal.key(user, {"calendar_event_facts": facts}))
            candidates.append(
                {"aliases": list(dict.fromkeys(choices)), "line": line, "row": row}
            )
        groups = [e["aliases"] for e in candidates]
        states = journal.statuses(previous + [k for group in groups for k in group])
        return [
            {"key": key, **candidates[i]}
            for i, key in module.select_events(groups, states, previous, True)
        ]

    def event_states(events, journal):
        keys = [list(dict.fromkeys([e["key"], *e.get("aliases", ())])) for e in events]
        states = journal.statuses([k for group in keys for k in group])
        result = {}
        for i, key in module.select_events(keys, states, [], False):
            events[i]["key"] = key
            result[key] = states[key]
        return result

    calendar_sync.verified_events = verified
    calendar_sync.import_aliases = aliases
    calendar_sync.event_states = event_states
