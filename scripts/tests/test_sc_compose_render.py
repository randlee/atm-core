"""The repository renderer supports both sc-compose 1.9 and 1.10 wheels."""
from pathlib import Path
import tempfile
import unittest

import sc_compose

from scripts.sc_compose_render import render_file


class RenderFileTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.template = self.root / "hello.md.j2"
        self.template.write_text("---\nrequired_variables:\n  - name\n---\nHello {{ name }}")

    def test_render_with_absolute_and_relative_templates(self) -> None:
        self.assertEqual(render_file(self.template, {"name": "Ada"}, root=self.root), "Hello Ada")
        self.assertEqual(render_file(Path("hello.md.j2"), {"name": "Ada"}, root=self.root), "Hello Ada")

    def test_render_rejects_missing_variable(self) -> None:
        error_type = getattr(sc_compose, "ScComposeError", RuntimeError)
        with self.assertRaisesRegex(error_type, "name") as caught:
            render_file(self.template, {}, root=self.root)
        self.assertIn("ERR_", str(caught.exception))

    def test_render_refuses_outside_root(self) -> None:
        with self.assertRaisesRegex(ValueError, "outside confining root"):
            render_file(self.root.parent / "outside.md.j2", {}, root=self.root)
