"""Trusted installation policy. No provider discovery or client capability flags."""

import json
from pathlib import Path

FORMATS = {"docx", "xlsx", "txt", "md", "csv", "tsv"}
LIMIT = 2 * 1024 * 1024


class Rejected(Exception):
    def __init__(self, code="invalid_document"):
        self.code = code


def require(test, code="invalid_document"):
    if not test:
        raise Rejected(code)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs))
    return obj


def decode(raw):
    return json.loads(
        raw, object_pairs_hook=unique, parse_constant=lambda _: require(False)
    )


def load(path):
    # The deployment mounts the policy read-only. No user-provided path.
    try:
        with Path(path).open("rb") as config:
            raw = config.read(262145)
        require(len(raw) <= 262144)
        config = decode(raw)
        require(
            set(config) == {"version", "rules"}
            and type(config["version"]) is int
            and config["version"] == 1
        )
        require(type(config["rules"]) is list)
        index = {}
        for rule in config["rules"]:
            require(
                set(rule)
                == {
                    "scope",
                    "endpoint",
                    "connection",
                    "model",
                    "formats",
                    "allow",
                    "verified",
                    "prefer",
                    "native_max_bytes",
                }
            )
            key = tuple(rule[k] for k in ("scope", "endpoint", "connection", "model"))
            require(all(type(x) is str and x and x.strip() == x for x in key))
            require(
                type(rule["native_max_bytes"]) is int
                and 0 <= rule["native_max_bytes"] <= LIMIT
            )
            require(rule["prefer"] in ("native", "tools"))
            for k, allowed in [
                ("allow", {"native", "tools"}),
                ("verified", {"native", "tools"}),
                ("formats", FORMATS),
            ]:
                require(
                    type(rule[k]) is list
                    and set(rule[k]) <= allowed
                    and len(rule[k]) == len(set(rule[k]))
                )
            require(rule["formats"])
            for fmt in rule["formats"]:
                entry = (*key, fmt)
                require(entry not in index)
                index[entry] = rule
        return index
    except (OSError, ValueError, TypeError, KeyError, Rejected, RecursionError) as exc:
        raise Rejected("document_policy_invalid") from exc


def choose(index, target, fmt, size, complex_layout):
    """Single immutable choice before any provider I/O. A missing fact never grants access."""
    rule = index.get(
        tuple(target[k] for k in ("scope", "endpoint", "connection", "model")) + (fmt,)
    )
    require(rule is not None, "document_route_denied")
    mode = target["requested"]
    require(mode in {"auto", "native", "tools"}, "document_mode_invalid")
    allowed = set(rule["allow"])
    require(allowed and (mode == "auto" or mode in allowed), "document_route_denied")
    eligible = allowed.intersection(rule["verified"])
    if target["tools"] is not True:
        eligible.discard("tools")
    reason = "native_unverified"
    if "native" not in allowed:
        reason = "native_forbidden"
    elif complex_layout:
        eligible.discard("native")
        reason = "local_features"
    elif size > rule["native_max_bytes"]:
        eligible.discard("native")
        reason = "native_size"
    if mode != "auto":
        require(mode in eligible, "document_mode_unavailable")
        return mode, "explicit"
    require(eligible, "document_mode_unavailable")
    if "tools" in eligible and rule["prefer"] == "tools":
        return "tools", "prefer_tools"
    if "native" in eligible:
        return "native", "verified_native"
    return "tools", reason
