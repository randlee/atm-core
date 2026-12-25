"""The kit renders through both sc-compose wheel shapes accepted by its floor.

Wheels up to 1.9.x build objects with constructors and raise exceptions.
Later wheels build objects with ``create()`` and return ``ScError`` values
instead of raising. Each fake module below has exactly one of those shapes.
"""

from __future__ import annotations

import importlib.util
import runpy
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest.mock import patch


PACKAGE_ROOT = next(path for path in Path(__file__).resolve().parents if (path / "install.py").is_file())
SCRIPTS = PACKAGE_ROOT / ".github" / "scripts"
RENDERED = 'name = "rendered"\n'


def _load(name: str, path: Path) -> types.ModuleType:
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


INSTALL = _load("sc_publish_install_wheels", PACKAGE_ROOT / "install.py")
GO_PACKAGE = PACKAGE_ROOT.parent / "go-native-module"
GO_INSTALL = None
if (GO_PACKAGE / "install.py").is_file():
    sys.path.insert(0, str(GO_PACKAGE))
    GO_INSTALL = _load("go_native_install_wheels", GO_PACKAGE / "install.py")
BOOTSTRAP = _load("bootstrap_sc_compose_wheels", SCRIPTS / "bootstrap_sc_compose.py")


class _Value:
    def __init__(self, **fields: object) -> None:
        self.__dict__.update(fields)


def legacy_wheel() -> types.ModuleType:
    """Return a module with the 1.9.0 shape: constructors, no create(), no ScError."""
    module = types.ModuleType("sc_compose")
    module.calls = []

    class ComposePolicy(_Value):
        pass

    class ComposeRequest(_Value):
        pass

    class ComposeMode:
        @staticmethod
        def file(path: str) -> _Value:
            return _Value(path=path)

    def compose_file(request: ComposeRequest) -> _Value:
        module.calls.append(request)
        return _Value(rendered_text=RENDERED)

    module.ComposePolicy = ComposePolicy
    module.ComposeRequest = ComposeRequest
    module.ComposeMode = ComposeMode
    module.compose_file = compose_file
    return module


def result_wheel(failing: str | None = None) -> types.ModuleType:
    """Return a module with the later shape: create() and ScError values.

    Direct construction raises, as in the later wheel. ``failing`` names the
    call that returns an ``ScError`` instead of a value.
    """
    module = types.ModuleType("sc_compose")
    module.calls = []

    class ScError:
        def __init__(self, message: str) -> None:
            self.message = message

    def result(name: str, value: object) -> object:
        return ScError(f"{name} failed") if name == failing else value

    class _Created(_Value):
        def __init__(self, **fields: object) -> None:
            raise TypeError("use create()")

        @classmethod
        def create(cls, **fields: object) -> object:
            value = cls.__new__(cls)
            value.__dict__.update(fields)
            return result(cls.__name__, value)

    class ComposePolicy(_Created):
        pass

    class ComposeRequest(_Created):
        pass

    class ComposeMode:
        @staticmethod
        def file(path: str) -> object:
            return result("ComposeMode", _Value(path=path))

    def compose_file(request: ComposeRequest) -> object:
        if isinstance(request, ScError):
            raise AssertionError("an ScError was passed on as a request")
        module.calls.append(request)
        return result("compose_file", _Value(rendered_text=RENDERED))

    module.ScError = ScError
    module.ComposePolicy = ComposePolicy
    module.ComposeRequest = ComposeRequest
    module.ComposeMode = ComposeMode
    module.compose_file = compose_file
    return module


def install_render(wheel: types.ModuleType, output: Path) -> None:
    # The values only feed the template; the fake wheel ignores them.
    with patch.dict(sys.modules, {"sc_compose": wheel}), patch.object(INSTALL, "template_values", return_value={}):
        INSTALL.render_template(Path("release/publish-artifacts.toml.j2"), {}, output)


def go_install_render(wheel: types.ModuleType, output: Path) -> None:
    with patch.dict(sys.modules, {"sc_compose": wheel}), patch.object(GO_INSTALL, "_template_values", return_value={}):
        GO_INSTALL.render_config({}, output)


def wrapper_render(wheel: types.ModuleType, directory: Path) -> Path:
    wrapper = BOOTSTRAP.write_cli_wrapper(directory, Path(sys.executable))
    with patch.dict(sys.modules, {"sc_compose": wheel}):
        namespace = runpy.run_path(str(wrapper), run_name="renderer")
    (directory / "vars.json").write_text("{}", encoding="utf-8")
    output = directory / "out.txt"
    argv = [
        "renderer", "render", "--mode", "file", "--root", str(directory),
        "--file", "template.j2", "--var-file", str(directory / "vars.json"),
        "--output", str(output),
    ]
    with patch.object(sys, "argv", argv):
        if namespace["main"]() != 0:
            raise AssertionError("renderer did not return 0")
    return output


class InstallRenderTemplateWheelTests(unittest.TestCase):
    def test_renders_with_both_wheel_shapes(self) -> None:
        for name, factory in (("1.9.0", legacy_wheel), ("create/ScError", result_wheel)):
            with self.subTest(wheel=name), tempfile.TemporaryDirectory() as temporary:
                wheel = factory()
                output = Path(temporary) / "out.toml"
                install_render(wheel, output)
                self.assertEqual(output.read_text(encoding="utf-8"), RENDERED)
                (request,) = wheel.calls
                self.assertTrue(request.policy.strict_undeclared_variables)
                self.assertEqual(request.mode.path, "release/publish-artifacts.toml.j2")

    def test_reports_every_returned_sc_error(self) -> None:
        for failing in ("ComposeMode", "ComposePolicy", "ComposeRequest", "compose_file"):
            with self.subTest(failing=failing), tempfile.TemporaryDirectory() as temporary:
                output = Path(temporary) / "out.toml"
                with self.assertRaisesRegex(RuntimeError, f"^{failing} failed$"):
                    install_render(result_wheel(failing), output)


@unittest.skipIf(GO_INSTALL is None, "go-native-module package is not present")
class GoNativeModuleRenderConfigWheelTests(unittest.TestCase):
    def test_renders_with_both_wheel_shapes(self) -> None:
        for name, factory in (("1.9.0", legacy_wheel), ("create/ScError", result_wheel)):
            with self.subTest(wheel=name), tempfile.TemporaryDirectory() as temporary:
                wheel = factory()
                output = Path(temporary) / "out.toml"
                go_install_render(wheel, output)
                self.assertEqual(output.read_text(encoding="utf-8"), RENDERED)
                (request,) = wheel.calls
                self.assertTrue(request.policy.strict_undeclared_variables)

    def test_reports_every_returned_sc_error(self) -> None:
        for failing in ("ComposeMode", "ComposePolicy", "ComposeRequest", "compose_file"):
            with self.subTest(failing=failing), tempfile.TemporaryDirectory() as temporary:
                with self.assertRaisesRegex(RuntimeError, f"^{failing} failed$"):
                    go_install_render(result_wheel(failing), Path(temporary) / "out.toml")


class RendererWrapperWheelTests(unittest.TestCase):
    def test_renders_with_both_wheel_shapes(self) -> None:
        for name, factory in (("1.9.0", legacy_wheel), ("create/ScError", result_wheel)):
            with self.subTest(wheel=name), tempfile.TemporaryDirectory() as temporary:
                wheel = factory()
                output = wrapper_render(wheel, Path(temporary))
                self.assertEqual(output.read_text(encoding="utf-8"), RENDERED)
                (request,) = wheel.calls
                self.assertFalse(request.policy.strict_undeclared_variables)
                self.assertEqual(request.mode.path, "template.j2")

    def test_reports_every_returned_sc_error(self) -> None:
        for failing in ("ComposeMode", "ComposePolicy", "ComposeRequest", "compose_file"):
            with self.subTest(failing=failing), tempfile.TemporaryDirectory() as temporary:
                with self.assertRaises(SystemExit) as raised:
                    wrapper_render(result_wheel(failing), Path(temporary))
                self.assertEqual(raised.exception.code, f"{failing} failed")


if __name__ == "__main__":
    unittest.main()
