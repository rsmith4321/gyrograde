"""Keep native resource-based startup in sync with the file-based QML tree."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


class EmbeddedUiResources(unittest.TestCase):
    def test_embedded_qml_and_javascript_match_the_sources(self):
        manifest = (ROOT / 'src/resources_qml.rs').read_text(encoding='utf-8')
        embedded = set(re.findall(r'"(src/ui/[^"\n]+\.(?:qml|js))"', manifest))
        sources = {
            path.relative_to(ROOT).as_posix()
            for path in (ROOT / 'src/ui').rglob('*')
            if path.is_file() and path.suffix in {'.qml', '.js'}
        }
        self.assertEqual(embedded, sources)

    def test_shared_component_types_are_registered_for_packaged_imports(self):
        components = ROOT / 'src/ui/components'
        declared = {line.split()[-1] for line in (components / 'qmldir').read_text().splitlines()
                    if line.split() and line.split()[-1].endswith('.qml')}
        self.assertEqual(declared, {path.name for path in components.glob('[A-Z]*.qml')})

    def test_declared_local_types_have_embedded_sources(self):
        manifest = (ROOT / 'src/resources_qml.rs').read_text(encoding='utf-8')
        for qmldir in (ROOT / 'src/ui').rglob('qmldir'):
            for line in qmldir.read_text(encoding='utf-8').splitlines():
                entry = line.split()
                if entry and Path(entry[-1]).suffix in {'.qml', '.js'}:
                    path = (qmldir.parent / entry[-1]).relative_to(ROOT).as_posix()
                    with self.subTest(path=path):
                        self.assertIn(f'"{path}"', manifest)


if __name__ == '__main__':
    unittest.main()
