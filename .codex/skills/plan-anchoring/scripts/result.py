"""Discriminated-union results for plan-anchoring scripts (Python 3.11 floor).

A function that can fail in an expected way returns ``Result[T, E]``: either
``Ok(value)`` or ``Err(error)``. Callers branch on ``isinstance(r, Err)`` (or
the ``ok`` literal) instead of catching exceptions. Exceptions are reserved for
bugs; a CLI converts an unexpected one to ``SCRIPT.INTERNAL`` at its boundary.
``utf8_stdio()`` and ``run_main()`` are the other shared CLI boundary: every
CLI's streams are UTF-8, and an interrupt anywhere in a CLI prints the typed
``CANCELED`` envelope and exits 130.

Standard library only.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
from typing import Any, Generic, Literal, Mapping, Optional, TypeVar, Union

T = TypeVar("T")
E = TypeVar("E")


@dataclass(frozen=True)
class Ok(Generic[T]):
    value: T
    ok: Literal[True] = field(default=True, init=False)


@dataclass(frozen=True)
class Err(Generic[E]):
    error: E
    ok: Literal[False] = field(default=False, init=False)


Result = Union[Ok[T], Err[E]]


class UsageError(Exception):
    """An argparse usage error that a CLI converts into its typed JSON envelope."""


class JsonArgumentParser(argparse.ArgumentParser):
    """Send usage failures through the caller's JSON error boundary."""

    def error(self, message: str) -> None:
        raise UsageError(f"{self.prog}: {message}")


def record_statements(record: Mapping[str, Any], modals: Optional[Mapping[str, str]] = None) -> list[str]:
    """Read a Raptor record's obligation text, optionally rendering its modal or ADR decision."""
    obligations = record.get("obligations") or {}
    listed = obligations.get("statements") or []
    if listed:
        out = []
        for statement in listed:
            if isinstance(statement, dict):
                text = str(statement.get("text") or "")
                modal = ((modals or {}).get(statement.get("modal"), str(statement.get("modal") or ""))
                         if modals is not None else "")
            else:
                text, modal = str(statement), ""
            out.append(text if not modal or modal in text else f"{modal} {text}")
        return out
    if modals is None:
        decision = (record.get("raptor") or {}).get("decision")
        text = decision.get("text") if isinstance(decision, dict) else decision
        return [text] if text else []
    return []


@dataclass(frozen=True)
class ToolError:
    """An expected failure: a stable ``code``, a ``message``, and the ``action`` that fixes it."""

    code: str
    message: str
    action: Optional[str] = None
    data: Optional[Mapping[str, Any]] = None

    def to_json(self) -> dict:
        return {
            "code": self.code,
            "message": self.message,
            "recoverable": False,
            "suggested_action": self.action,
        }


def err(code: str, message: str, action: Optional[str] = None,
        data: Optional[Mapping[str, Any]] = None) -> Err[ToolError]:
    return Err(ToolError(code=code, message=message, action=action, data=data))


def utf8_stdio() -> None:
    """Make this process's stdin, stdout and stderr UTF-8, whatever the platform or locale.

    Every plan-anchor CLI's output is UTF-8, and it reads stdin as UTF-8 as it
    reads files. A child Python on Windows otherwise uses the locale code page
    (cp1252) for piped streams, so a character such as ``·`` reaches a UTF-8
    reader as an undecodable byte. Each CLI calls this at its entry point; a
    stream that cannot be reconfigured (a test's StringIO) is left alone.
    """
    import sys

    for stream in (sys.stdin, sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            try:
                reconfigure(encoding="utf-8")
            except (ValueError, OSError):
                pass


CANCELED_EXIT = 130


def canceled_envelope() -> dict:
    """What every plan-anchor CLI prints when it is interrupted, with or without the sc-decidr wheel."""
    error = dict(ToolError("CANCELED", "interrupted before the command finished",
                           "Rerun the command; nothing partial was reported as complete.").to_json(), recoverable=True)
    return {"success": False, "data": None, "error": error, "canceled": True, "aborted_by": "user"}


def run_main(main: Any) -> int:
    """A CLI entry point: UTF-8 streams, then ``main()``; an interrupt anywhere becomes the CANCELED envelope and 130.

    ``KeyboardInterrupt`` is not an ``Exception``, so each CLI's own ``except Exception`` boundary lets it through
    to here instead of reporting it as ``SCRIPT.INTERNAL``.
    """
    import json
    import sys

    try:
        utf8_stdio()
        return main()
    except KeyboardInterrupt:
        try:
            print(json.dumps(canceled_envelope(), indent=2, sort_keys=True, ensure_ascii=False))
            sys.stdout.flush()
        except (OSError, ValueError):
            pass  # stdout is gone; the exit code still says canceled
        return CANCELED_EXIT
