"""Decode finding outcome text consistently in phase and wave reports."""


def outcome(value: str | None) -> str:
    return (value or "open").split()[0].rstrip(":")
