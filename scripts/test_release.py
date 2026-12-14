"""Exercise release policy without credentials, network access or a Rust build."""
import contextlib
import hashlib
import io
from pathlib import Path
import subprocess as sp
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

if __package__:
    from . import release
else:
    import release


class SigningTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tool = Path(temp.name).resolve() / "signtool.exe"
        self.tool.touch()
        self.url = "https://timestamp.invalid/rfc3161"
        self.cert = "ab" * 20
        self.options = ["--signtool", str(self.tool), "--windows-cert", self.cert,
                        "--timestamp-url", self.url]

    def cli(self, *args, platform="win32"):
        with patch.object(release.sys, "platform", platform), \
                patch.object(release.sys, "argv", ["release.py", *args]), \
                patch.object(release, "git", side_effect=AssertionError("unexpected build")), \
                contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
            release.main()

    def test_partial_or_unsupported_signing_cannot_fall_back_to_unsigned(self):
        for args in (["--windows-cert", self.cert], ["--windows-store", "LocalMachine"],
                     ["--timestamp-url", self.url], self.options[:-2], ["--signtool", str(self.tool)]):
            with self.subTest(args=args), self.assertRaises(SystemExit) as exc:
                self.cli("out", *args)
            self.assertEqual(exc.exception.code, 2)
        with self.assertRaises(SystemExit):
            self.cli("out", *self.options, platform="linux")

    def test_reject_bad_inputs_before_signing(self):
        for cert, url in (("bad", self.url), (self.cert, "file:///test"),
                          (self.cert, "https://user:password@timestamp.invalid/")):
            with self.assertRaises(ValueError):
                release.WindowsSigner(self.tool, cert, url, "CurrentUser")

    def test_preflight_only_and_missing_key(self):
        with patch.object(release, "powershell") as ps:
            self.cli("--check-signing", *self.options)
            self.assertEqual(ps.call_args.kwargs, {"DDB_STORE": "CurrentUser", "DDB_SIGNER": self.cert.upper()})
            ps.side_effect = sp.CalledProcessError(1, ["powershell"])
            with self.assertRaises(SystemExit):
                self.cli("out", *self.options)

    def test_explicit_certificate_digest_timestamp_and_store(self):
        exe = self.tool.with_name("demo.exe")
        for store in ("CurrentUser", "LocalMachine"):
            signer = release.WindowsSigner(self.tool, self.cert, self.url, store)
            with patch.object(sp, "run") as run:
                signer.sign(exe)
                machine = ["/sm"] if store == "LocalMachine" else []
                run.assert_called_once_with([self.tool, "sign", "/s", "My", *machine,
                                             "/sha1", self.cert.upper(), "/fd", "SHA256",
                                             "/tr", self.url, "/td", "SHA256", exe],
                                            check=True, timeout=180)

    def test_warning_fails_verification(self):
        signer = release.WindowsSigner(self.tool, self.cert, self.url, "CurrentUser")
        with patch.object(sp, "run", side_effect=sp.CalledProcessError(2, ["signtool"])) as run, \
                patch.object(release, "powershell") as ps, self.assertRaises(sp.CalledProcessError):
            signer.verify(self.tool)
        run.assert_called_once_with([self.tool, "verify", "/pa", "/all", "/tw", self.tool],
                                    check=True, timeout=120)
        ps.assert_not_called()

    def test_only_completed_archives_reach_the_manifest(self):
        destination = self.tool.parent / "out"
        manifest = destination / "SHA256SUMS"
        for signed in (True, False):
            output = destination if signed else self.tool.parent / "local"
            args = self.options if signed else []
            with patch.object(release.sys, "platform", "win32"), \
                    patch.object(release.sys, "argv", ["release.py", str(output), *args]), \
                    patch.object(release, "git", side_effect=[b"rev", b'[workspace.package]\nversion="1"',
                                                            b'{"version":"1"}'] * 2), \
                    patch.object(release, "powershell"), patch.object(release, "resources", return_value={}), \
                    patch.object(release, "binaries", return_value={}), patch.object(release, "verify"), \
                    patch.object(release, "windows") as windows, contextlib.redirect_stderr(io.StringIO()), \
                    contextlib.redirect_stdout(io.StringIO()):
                if signed:
                    windows.side_effect = sp.CalledProcessError(2, ["signtool"])
                    with self.assertRaises(sp.CalledProcessError):
                        release.main()
                    self.assertFalse(manifest.exists())
                    self.assertFalse(destination.exists())
                    windows.side_effect = None
                windows.return_value = b"final archive"
                release.main()
                signer = windows.call_args.args[-1]
                if signed:
                    self.assertEqual(signer.thumbprint, self.cert.upper())
                else:
                    self.assertIsNone(signer)
                digest = hashlib.sha256(windows.return_value).hexdigest()
                self.assertIn(f"{digest}  diagonaldb-1-windows-x86_64.zip",
                              (output / "SHA256SUMS").read_text().splitlines())

    def test_check_both_extracted_signatures_before_execution(self):
        src = io.BytesIO()
        with zipfile.ZipFile(src, "w") as archive:
            for name in release.TOOLS:
                archive.writestr(f"target/x86_64-pc-windows-msvc/release/{name}.exe", b"built")
        checked = []

        def verify(exe):
            self.assertEqual(exe.parent.name, "bin")
            self.assertEqual(exe.read_bytes(), b"signed")
            checked.append(exe.stem)
            if len(checked) == 2:
                raise ValueError("untrusted publisher")

        signer = Mock()
        signer.sign.side_effect = lambda exe: exe.write_bytes(b"signed")
        signer.verify.side_effect = verify
        with patch.object(release, "git", return_value=src.getvalue()), patch.object(sp, "run") as run, \
                patch.object(sp, "check_output") as launch, self.assertRaisesRegex(ValueError, "untrusted"):
            release.windows("HEAD", {}, "package", "1.0.0", signer)
        self.assertEqual(checked, list(release.TOOLS))
        self.assertEqual(run.call_count, 1)
        self.assertEqual(run.call_args.args[0][0], "cargo")
        launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
