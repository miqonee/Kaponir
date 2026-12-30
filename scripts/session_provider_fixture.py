"""Fake provider for the session protocol in local console integration tests."""
import json
import re


def session_reply(body, projects=(), *, masks=None):
    if masks is None:
        masks = {word: "PROJ" for word in projects}
    if body.get('response_format') != {'type': 'json_object'}:
        return None
    content = body['messages'][-1]['content']
    if content.startswith('{'):
        return None
    assert body.get('stream') is False
    if content.endswith('\nIs there any overlooked confidential field?'):
        return 'review', {'missing': False}
    if '\nOutput ' in content:
        records, template = content.rsplit('\nOutput ', 1)
        result = {key: 'O' for key in json.loads(template)}
        for line in records.splitlines():
            if line.startswith('["q'):
                key, kinds, value, *_ = json.loads(line)
                if value in masks:
                    assert masks[value] in kinds and key in result
                    result[key] = 'M/' + masks[value]
        return 'review', result
    assert re.search(r'(?m)^\d+@\d+:\w+\|', content), content
    matches = {}
    for value, kind in masks.items():
        if value in content:
            matches.setdefault(kind, []).append(value)
    return 'scan', matches
