import importlib.util
from pathlib import Path
import shutil
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('sync_native_contracts', ROOT / 'scripts' / 'sync-native-contracts.py')
contracts = importlib.util.module_from_spec(spec)
spec.loader.exec_module(contracts)


class NativeContractsCheckTests(unittest.TestCase):
    def fixture(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        (root / 'CORE_REF').write_text((ROOT / 'CORE_REF').read_text())
        shared = root / 'server' / 'shared'
        shared.mkdir(parents=True)
        shutil.copy2(ROOT / 'server/shared/NATIVE_CONTRACTS.json', shared / 'NATIVE_CONTRACTS.json')
        for name in ('core', 'playback-gateway', 'live'):
            shutil.copytree(ROOT / 'server/shared' / name, shared / name)
        return root

    def test_accepts_vendored_sources_matching_pinned_commits(self):
        contracts.check(self.fixture())

    def test_rejects_vendored_core_that_differs_from_its_pinned_commit(self):
        root = self.fixture()
        target = root / 'server/shared/core/crates/viptv-core/src/policy/mod.rs'
        target.write_text(target.read_text().replace(
            'viptv_engine::playback::reached_completion_seconds(num(v, "position"), num(v, "duration"))',
            'num(v, "duration") > 0.0 && num(v, "position") / num(v, "duration") >= 0.95',
        ))
        with self.assertRaisesRegex(SystemExit, 'core'):
            contracts.check(root)

    def test_rejects_manifest_revision_that_differs_from_the_pinned_ref(self):
        root = self.fixture()
        (root / 'CORE_REF').write_text('0' * 40 + '\n')
        with self.assertRaisesRegex(SystemExit, 'revision'):
            contracts.check(root)


if __name__ == '__main__':
    unittest.main()
