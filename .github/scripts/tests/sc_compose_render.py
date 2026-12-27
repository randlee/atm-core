"""Render one template in tests with every sc-compose wheel the kit's floor accepts."""

from __future__ import annotations

from pathlib import Path


class RenderFailed(Exception):
    """sc-compose refused the render; the text is its message."""


def render_text(root: Path, template: str, variables: dict[str, object], *, strict: bool = True) -> str:
    import sc_compose

    # Remove the 1.9.0 fallback when SC_COMPOSE_VERSION is 1.10.0 or later.
    def checked(value):
        if isinstance(value, getattr(sc_compose, "ScError", ())):
            raise RenderFailed(value.message)
        return value

    policy = getattr(sc_compose.ComposePolicy, "create", sc_compose.ComposePolicy)
    request = getattr(sc_compose.ComposeRequest, "create", sc_compose.ComposeRequest)
    try:
        composed = checked(sc_compose.compose_file(checked(request(
            root=root,
            mode=checked(sc_compose.ComposeMode.file(template)),
            vars_input=variables,
            policy=checked(policy(strict_undeclared_variables=strict)),
        ))))
    except getattr(sc_compose, "ScComposeError", ()) as error:
        raise RenderFailed(str(error)) from error
    return composed.rendered_text
