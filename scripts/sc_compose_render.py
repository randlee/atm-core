"""Root-confined Python-wheel rendering for repository sc-compose templates."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import sc_compose


def _value(result: Any) -> Any:
    """Convert the 1.10 wheel's error values into raised diagnostics."""
    error_type = getattr(sc_compose, "ScError", None)
    if error_type is not None and isinstance(result, error_type):
        message = result.message
        raise RuntimeError(message if message.startswith(result.code) else f"{result.code}: {message}")
    return result


def render_file(template: Path, variables: dict[str, Any], *, root: Path, strict: bool = True) -> str:
    """Render one template through the wheel while confining it to ``root``."""

    resolved_root = root.resolve()
    template_path = template.resolve() if template.is_absolute() else (resolved_root / template).resolve()
    try:
        relative_template = template_path.relative_to(resolved_root)
    except ValueError as error:
        raise ValueError(f"template {template} is outside confining root {resolved_root}") from error
    policy_type, request_type = sc_compose.ComposePolicy, sc_compose.ComposeRequest
    policy = _value(getattr(policy_type, "create", policy_type)(strict_undeclared_variables=strict))
    mode = _value(sc_compose.ComposeMode.file(str(relative_template)))
    request = _value(getattr(request_type, "create", request_type)(
        root=resolved_root, mode=mode, vars_input=variables, policy=policy,
    ))
    return _value(sc_compose.compose_file(request)).rendered_text
