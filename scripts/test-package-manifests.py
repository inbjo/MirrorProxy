"""Exercise generated multi-architecture package-manager metadata offline."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class ManifestTests(unittest.TestCase):
    def test_architectures_keep_their_own_urls_and_checksums(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            artifacts = root / 'artifacts'
            artifacts.mkdir()
            targets = [
                'x86_64-unknown-linux-musl.tar.gz',
                'x86_64-apple-darwin.tar.gz',
                'aarch64-apple-darwin.tar.gz',
                'x86_64-pc-windows-msvc.zip',
                'aarch64-pc-windows-msvc.zip',
            ]
            hashes = {}
            for index, target in enumerate(targets, 1):
                name = 'mirrorproxy-client-' + target
                hashes[name] = f'{index:064x}'
                (artifacts / (name + '.sha256')).write_text(f'{hashes[name]}  {name}\n')
            output = root / 'manifests'
            subprocess.run(['bash', str(Path(__file__).with_name('generate-package-manifests.sh')),
                            '1.7.3', str(artifacts), str(output)], check=True,
                           env={**os.environ, 'MIRRORPROXY_RELEASE_DATE': '2026-11-02'})
            scoop = json.loads((output / 'mirrorproxy.json').read_text())
            winget = (output / 'winget/manifests/i/Inbjo/MirrorProxy/1.7.3/Inbjo.MirrorProxy.installer.yaml').read_text()
            self.assertEqual(set(scoop['architecture']), {'64bit', 'arm64'})
            common = winget.split('\nInstallers:\n')[0]
            self.assertIn('\nNestedInstallerFiles:\n- RelativeFilePath: mirrorproxy.exe\n  PortableCommandAlias: mirrorproxy\n', common)
            self.assertIn('ReleaseDate: 2026-11-02', common)
            self.assertIn('ManifestVersion: 1.10.0', winget)
            for scoop_arch, winget_arch, target in [('64bit', 'x64', targets[3]), ('arm64', 'arm64', targets[4])]:
                name = 'mirrorproxy-client-' + target
                self.assertTrue(scoop['architecture'][scoop_arch]['url'].endswith('/' + name))
                self.assertEqual(scoop['architecture'][scoop_arch]['hash'], hashes[name])
                self.assertIn('/v$version/' + name, scoop['autoupdate']['architecture'][scoop_arch]['url'])
                entry = winget.split('- Architecture: ' + winget_arch + '\n')[1].split('- Architecture:')[0]
                self.assertIn('/' + name, entry)
                self.assertIn('InstallerSha256: ' + hashes[name].upper(), entry)
                self.assertNotIn('Dependencies:', entry)
                self.assertNotIn('NestedInstallerFiles:', entry)
            locale = (output / 'winget/manifests/i/Inbjo/MirrorProxy/1.7.3/Inbjo.MirrorProxy.locale.en-US.yaml').read_text()
            # The generator resolves the repository from GITHUB_REPOSITORY and
            # only falls back to the upstream default locally; the expectation
            # must follow the same source so forks and mirrors stay green.
            repository = os.environ.get('GITHUB_REPOSITORY', 'inbjo/MirrorProxy')
            self.assertIn(f'ReleaseNotesUrl: https://github.com/{repository}/releases/tag/v1.7.3', locale)
            self.assertIn(f'Documentations:\n- DocumentLabel: Wiki\n  DocumentUrl: https://github.com/{repository}/wiki', locale)
            brew = (output / 'mirrorproxy.rb').read_text()
            for target in targets[:3]:
                self.assertIn('/mirrorproxy-client-' + target, brew)
            # Regenerating manifests for immutable older releases must retain
            # their runtime dependency; fixed and future releases must omit it.
            for version in ['1.6.0', '1.7.1', '1.7.2', '1.7.10', '1.8.0', '2.0.0']:
                with self.subTest(version=version):
                    subprocess.run(['bash', str(Path(__file__).with_name('generate-package-manifests.sh')),
                                    version, str(artifacts), str(output)], check=True,
                                   env={**os.environ, 'MIRRORPROXY_RELEASE_DATE': '2026-11-02'})
                    manifest = (output / f'winget/manifests/i/Inbjo/MirrorProxy/{version}/Inbjo.MirrorProxy.installer.yaml').read_text()
                    legacy = tuple(map(int, version.split('.'))) <= (1, 7, 2)
                    for architecture in ['x64', 'arm64']:
                        self.assertEqual(f'PackageIdentifier: Microsoft.VCRedist.2015+.{architecture}' in manifest, legacy)


if __name__ == '__main__':
    unittest.main()
