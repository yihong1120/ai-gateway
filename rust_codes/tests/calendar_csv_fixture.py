"""Parse a real CSV upload as the isolated Netask server would."""

import csv
import io
from email import policy
from email.parser import BytesParser
from urllib.parse import unquote


def staged_rows(content_type, body):
    """Read the actual uploaded CSV and emulate CM_Import's column projection."""
    message = BytesParser(policy=policy.default).parsebytes(
        b"Content-Type: " + content_type.encode() + b"\r\n\r\n" + body
    )
    parts = {
        p.get_param("name", header="content-disposition"): p
        for p in message.iter_parts()
    }
    assert parts["ap_name"].get_content() == "CM_Import"
    assert parts["importfile"].get_filename() == "calendar.csv"
    text = unquote(parts["importfile"].get_payload(decode=True).decode("utf-8-sig"))
    rows = []
    for record in csv.DictReader(io.StringIO(text, newline="")):
        row = [""] * 29
        for column, index in {
            "Subject": 0,
            "Start Date": 1,
            "Start Time": 2,
            "End Date": 3,
            "End Time": 4,
            "All day event": 5,
            "Private": 6,
            "Description": 19,
            "Priority": 20,
            "Categories": 21,
            **{f"Custom Field{i}": 22 + i for i in range(1, 6)},
        }.items():
            row[index] = record[column]
        rows.append(row)
    assert rows
    return rows
