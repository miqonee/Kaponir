"""Fake provider for the session protocol in local console integration tests."""
import json
import re


def session_reply(body, projects=()):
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
                if value in projects:
                    assert 'PROJ' in kinds and key in result
                    result[key] = 'M/PROJ'
        return 'review', result
    assert re.search(r'(?m)^\d+@\d+:\w+\|', content), content
    matches = [word for word in projects if word in content]
    return 'scan', {'PROJ': matches} if matches else {}
