import importlib.util
from pathlib import Path
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]

def load(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

contract = load("check_ui_components")
sync = load("sync_ui_tokens")

class UIContractTests(unittest.TestCase):
    def test_detects_new_literal_and_button_without_counting_comments(self):
        with tempfile.TemporaryDirectory() as folder:
            ui = Path(folder)
            (ui / "page.rs").write_text(
                '// Button::new("ignored")\n'
                'let example = r#"rgb(0xffffff)"#;\n'
                'let button = Button::new("new").rounded(px(5.0)).bg(rgb(0xabcabc));\n'
            )
            found = contract.inventory(ui)
            self.assertEqual(found, {"page.rs": {
                "direct-button": 1, "literal-color": 1, "literal-radius": 1,
            }})
            self.assertEqual(len(contract.violations(found, {})), 3)
            self.assertEqual(contract.violations(found, found), [])

    def test_browser_roles_follow_desktop_signature_palettes(self):
        source = sync.THEME.read_text()
        light, dark = (sync.tokens(source, mode) for mode in ("cream", "midnight"))
        self.assertEqual(light.keys(), dark.keys())
        self.assertNotEqual(light["canvas"], dark["canvas"])
        self.assertNotEqual(light["warning"], dark["warning"])
        block = sync.css(":host", 2, light, dark)
        self.assertIn("prefers-color-scheme: dark", block)
        for role in light:
            self.assertEqual(block.count(f"--qio-{role}:"), 2)

if __name__ == "__main__":
    unittest.main()
