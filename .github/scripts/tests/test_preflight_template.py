"""Strict rendering of the packaged preflight assignment."""

import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

from sc_compose_render import RenderFailed, render_text


PACKAGE_ROOT = next(
    path for path in Path(__file__).resolve().parents if (path / "install.py").is_file()
)

TEMPLATE = ".claude/skills/publishing/preflight.xml.j2"


class PreflightTemplateTests(unittest.TestCase):
    def test_optional_published_channels_strict_render(self) -> None:
        context = {
            "task_id": "preflight",
            "recipient": "lead",
            "release_version": "1.2.3",
            "candidate_ref": "release/1.2.3",
            "candidate_commit": "abc123",
            "starting_state": "release",
            "preflight_stage": "readiness",
            "worktree_path": "/tmp/worktree",
            "branch": "release/1.2.3",
            "manifest_path": "release/publish-artifacts.toml",
        }
        for value in (None, "", "crates_io"):
            with self.subTest(value=value):
                variables = dict(context)
                if value is not None:
                    variables["already_published_channels"] = value
                document = ET.fromstring(render_text(PACKAGE_ROOT, TEMPLATE, variables))
                self.assertEqual(
                    document.findtext("release/already-published-channels") or "",
                    value or "",
                )
        del context["recipient"]
        with self.assertRaisesRegex(RenderFailed, "missing required variable: recipient"):
            render_text(PACKAGE_ROOT, TEMPLATE, context)
