"""Redaction for judge-jev output. Standard library only."""

from __future__ import annotations

import os
import re


BEARER_RE = re.compile(r"(?i)(bearer\s+)[^\s\"']+")


def redact_sensitive(value):
    """Use the wheel's shared redactor, with a no-wheel fallback for startup errors."""
    try:
        from decidr_client import redact_sensitive as redact
    except ImportError:
        return _fallback_redact(value)
    return redact(value)


def _fallback_redact(value):
    """Mask the legacy TypeSafe key and bearer tokens when the wheel cannot import."""
    api_key = os.environ.get("TYPESAFE_API_KEY", "")

    def text(child):
        if not isinstance(child, str):
            return child
        if api_key:
            child = child.replace(api_key, "<redacted>")
        return BEARER_RE.sub(r"\1<redacted>", child)

    if not isinstance(value, (dict, list, tuple)):
        return text(value)
    root = {} if isinstance(value, dict) else []
    stack = [(value, iter(value.items() if isinstance(value, dict) else value), root, None)]
    while stack:
        source, items, out, key = stack[-1]
        try:
            item = next(items)
        except StopIteration:
            stack.pop()
            done = tuple(out) if isinstance(source, tuple) else out
            if not stack:
                return done
            parent = stack[-1][2]
            if isinstance(parent, dict):
                parent[key] = done
            else:
                parent.append(done)
            continue
        child_key, child = item if isinstance(source, dict) else (None, item)
        if isinstance(child, (dict, list, tuple)):
            target = {} if isinstance(child, dict) else []
            stack.append((child, iter(child.items() if isinstance(child, dict) else child), target, child_key))
        else:
            target = text(child)
            if isinstance(out, dict):
                out[child_key] = target
            else:
                out.append(target)
    return root
