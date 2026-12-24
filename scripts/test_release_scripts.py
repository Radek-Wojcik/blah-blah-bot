"""Tests for release scripts and installer guard wiring (standard library only).

Run from the repository root: python -m unittest scripts.test_release_scripts
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_versions  # noqa: E402
import release_notes  # noqa: E402

CHANGELOG = """# Changelog

## [Unreleased]

### Fixed

- Something not released yet.

## [0.5.0] - 2026-11-16

### Added

- Cycles.

## [0.4.0] - 2026-11-01

### Added

- Speakers.

## [0.3.0] - 2026-10-01

## [0.2.0] - 2026-09-01

- Old.

[Unreleased]: https://example.invalid/compare/v0.5.0...HEAD
[0.2.0]: https://example.invalid/releases/tag/v0.2.0
"""


class ReleaseNotes(unittest.TestCase):
    def test_returns_only_the_requested_section(self) -> None:
        text = release_notes.extract(CHANGELOG, "0.5.0")
        self.assertIn("### Added", text)
        self.assertIn("Cycles.", text)
        self.assertNotIn("Speakers.", text)
        self.assertNotIn("not released yet", text)

    def test_accepts_a_leading_v(self) -> None:
        self.assertEqual(release_notes.extract(CHANGELOG, "v0.4.0"), "### Added\n\n- Speakers.\n")

    def test_missing_section_fails(self) -> None:
        with self.assertRaises(ValueError):
            release_notes.extract(CHANGELOG, "9.9.9")

    def test_empty_section_fails(self) -> None:
        with self.assertRaises(ValueError):
            release_notes.extract(CHANGELOG, "0.3.0")

    def test_last_section_drops_reference_links(self) -> None:
        self.assertEqual(release_notes.extract(CHANGELOG, "0.2.0"), "- Old.\n")

    def test_a_version_is_not_matched_by_prefix(self) -> None:
        with self.assertRaises(ValueError):
            release_notes.extract(CHANGELOG, "0.5")

    def test_real_changelog_has_the_current_release(self) -> None:
        versions = check_versions.collect(check_versions.ROOT)
        current = versions["ui/package.json"]
        text = (release_notes.ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
        self.assertTrue(release_notes.extract(text, current))


class Versions(unittest.TestCase):
    SAME = {"a": "1.0.0", "b": "1.0.0"}

    def test_consistent(self) -> None:
        self.assertEqual(check_versions.check(self.SAME), [])

    def test_mismatch(self) -> None:
        problems = check_versions.check({"a": "1.0.0", "b": "1.0.1"})
        self.assertTrue(any("differ" in p for p in problems))

    def test_missing_version(self) -> None:
        self.assertTrue(check_versions.check({"a": "1.0.0", "b": None}))

    def test_pre_release_is_rejected(self) -> None:
        self.assertTrue(check_versions.check({"a": "1.0.0-rc.1"}))

    def test_tag_must_match(self) -> None:
        self.assertEqual(check_versions.check(self.SAME, "v1.0.0"), [])
        self.assertTrue(check_versions.check(self.SAME, "v1.0.1"))

    def test_parsers(self) -> None:
        toml = (
            '[package]\nversion = "9.9.9"\n\n[workspace.package]\nedition = "2021"\n'
            'version = "1.2.3"\n\n[x]\nversion = "4"\n'
        )
        self.assertEqual(check_versions.cargo_workspace_version(toml), "1.2.3")
        lock = 'name = "other"\nversion = "0.1.0"\n\n[[package]]\nname = "app"\nversion = "1.2.3"\n'
        self.assertEqual(check_versions.cargo_lock_version(lock, "app"), "1.2.3")

    def test_real_repository_is_consistent(self) -> None:
        versions = check_versions.collect(check_versions.ROOT)
        for key in (
            "extension/manifest.json",
            "extension/package.json",
            "extension/package-lock.json",
            "extension/package-lock.json (root package)",
        ):
            self.assertIn(key, versions)
        self.assertEqual(check_versions.check(versions), [])

    def test_extension_version_mismatch_fails(self) -> None:
        def write_repo(
            root: Path,
            manifest_ver: str = "1.0.0",
            pkg_ver: str = "1.0.0",
            lock_top_ver: str = "1.0.0",
            lock_root_ver: str = "1.0.0",
        ) -> None:
            (root / "crates" / "app").mkdir(parents=True, exist_ok=True)
            (root / "ui").mkdir(parents=True, exist_ok=True)
            (root / "extension").mkdir(parents=True, exist_ok=True)
            (root / "Cargo.toml").write_text(
                '[workspace.package]\nversion = "1.0.0"\n', encoding="utf-8"
            )
            (root / "Cargo.lock").write_text(
                '[[package]]\nname = "app"\nversion = "1.0.0"\n', encoding="utf-8"
            )
            (root / "crates" / "app" / "tauri.conf.json").write_text(
                json.dumps({"version": "1.0.0"}), encoding="utf-8"
            )
            (root / "ui" / "package.json").write_text(
                json.dumps({"version": "1.0.0"}), encoding="utf-8"
            )
            (root / "ui" / "package-lock.json").write_text(
                json.dumps({"version": "1.0.0", "packages": {"": {"version": "1.0.0"}}}),
                encoding="utf-8",
            )
            (root / "extension" / "manifest.json").write_text(
                json.dumps({"version": manifest_ver}), encoding="utf-8"
            )
            (root / "extension" / "package.json").write_text(
                json.dumps({"version": pkg_ver}), encoding="utf-8"
            )
            (root / "extension" / "package-lock.json").write_text(
                json.dumps(
                    {
                        "version": lock_top_ver,
                        "packages": {
                            "": {"version": lock_root_ver},
                            "node_modules/other": {"version": "0.7.0"},
                        },
                    }
                ),
                encoding="utf-8",
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_repo(root)
            self.assertEqual(check_versions.check(check_versions.collect(root)), [])

            cases = [
                ("manifest", {"manifest_ver": "0.7.0"}, "extension/manifest.json"),
                ("package.json", {"pkg_ver": "0.7.0"}, "extension/package.json"),
                ("lock top-level", {"lock_top_ver": "0.7.0"}, "extension/package-lock.json"),
                (
                    "lock root package",
                    {"lock_root_ver": "0.7.0"},
                    "extension/package-lock.json (root package)",
                ),
            ]
            for label, kwargs, expected_key in cases:
                with self.subTest(label=label):
                    write_repo(root, **kwargs)
                    problems = check_versions.check(check_versions.collect(root))
                    self.assertTrue(any("differ" in p for p in problems), problems)
                    self.assertTrue(any(expected_key in p for p in problems), problems)


class BundleGuard(unittest.TestCase):
    def test_build_installer_sets_and_restores_installer_build_flag(self) -> None:
        script = (check_versions.ROOT / "scripts" / "build-installer.ps1").read_text(encoding="utf-8")
        self.assertRegex(script, r'\$env:BBB_INSTALLER_BUILD\s*=\s*"1"')
        self.assertRegex(
            script,
            r"finally\s*\{[^}]*\$env:BBB_INSTALLER_BUILD\s*=\s*(\$null|\$saved\w+)",
        )

    def test_build_installer_invokes_tauri_build_with_bundle_config(self) -> None:
        script = (check_versions.ROOT / "scripts" / "build-installer.ps1").read_text(encoding="utf-8")
        self.assertIn("tauri.bundle.conf.json", script)
        self.assertRegex(script, r"&\s*\$tauri\s+build\b.*@configs")

    def test_build_rs_enforces_guard_on_tauri_config_and_installer_build(self) -> None:
        build_rs = (check_versions.ROOT / "crates" / "app" / "build.rs").read_text(encoding="utf-8")
        self.assertIn("TAURI_CONFIG", build_rs)
        self.assertIn("BBB_INSTALLER_BUILD", build_rs)
        self.assertIn("should_enforce", build_rs)
        self.assertIn("check_bundle_resources", build_rs)
        self.assertIsNotNone(
            re.search(r'env::var\("TAURI_CONFIG"\)', build_rs),
            "build.rs must read TAURI_CONFIG",
        )
        self.assertIsNotNone(
            re.search(r'env::var\("BBB_INSTALLER_BUILD"\)', build_rs),
            "build.rs must read BBB_INSTALLER_BUILD",
        )


class ReleaseExtensionZip(unittest.TestCase):
    """The extension zip promised by docs/decisions/0021 is part of the release."""

    WORKFLOW = (check_versions.ROOT / ".github" / "workflows" / "release.yml").read_text(
        encoding="utf-8"
    )

    def test_zip_is_packed_checksummed_and_attached(self) -> None:
        text = self.WORKFLOW
        installer = text.index("./scripts/build-installer.ps1")
        pack = text.find("npm run pack")
        verify = text.index("Get-Content SHA256SUMS.txt")
        # build-installer.ps1 empties target/installer, so the zip is added after it and
        # before the checksum file is verified.
        self.assertTrue(installer < pack < verify, "extension zip is not packed in order")
        self.assertIn("blah-blah-bot-extension-$version.zip", text)
        self.assertRegex(text, r"AppendAllText\(\$sums,")
        create = text[text.index("gh release create") :]
        self.assertIn("$extension.FullName", create)


class SigningHookContract(unittest.TestCase):
    SCRIPT = Path(__file__).resolve().parent / "build-installer.ps1"

    def test_validates_sign_command_and_writes_utf8_no_bom(self) -> None:
        text = self.SCRIPT.read_text(encoding="utf-8")
        self.assertIn("BBB_SIGN_COMMAND", text)
        self.assertIn("Resolve-SignCommand", text)
        self.assertIn("%1", text)
        self.assertIn("UTF8Encoding($false)", text)
        self.assertNotRegex(text, r"Set-Content\s+-LiteralPath\s+\$signConfig.*-Encoding\s+utf8")

    EXTRACT = (
        "$ErrorActionPreference = 'Stop'; "
        "$ast = [System.Management.Automation.Language.Parser]::ParseFile("
        "$env:BBB_TEST_SCRIPT, [ref]$null, [ref]$null); "
        "$fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language."
        "FunctionDefinitionAst] -and $n.Name -eq 'Resolve-SignCommand' }, $true); "
        "Invoke-Expression $fn.Extent.Text; "
    )

    def resolve(self, raw: str) -> subprocess.CompletedProcess[str]:
        """Run the real Resolve-SignCommand on fake input; nothing is signed or written."""
        powershell = shutil.which("powershell") or shutil.which("pwsh")
        if powershell is None:
            self.skipTest("PowerShell is not available")
        env = dict(os.environ, BBB_TEST_SCRIPT=str(self.SCRIPT), BBB_TEST_INPUT=raw)
        command = self.EXTRACT + (
            "$r = Resolve-SignCommand $env:BBB_TEST_INPUT; "
            "if ($r -is [string]) { 'string' } else { 'object' }"
        )
        return subprocess.run(
            [powershell, "-NoProfile", "-NonInteractive", "-Command", command],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=env,
            timeout=120,
            check=False,
        )

    def test_resolve_sign_command_accepts_valid_input(self) -> None:
        plain = self.resolve("signtool sign /fd sha256 %1")
        self.assertEqual(plain.returncode, 0, plain.stderr)
        self.assertEqual(plain.stdout.strip(), "string")
        structured = self.resolve('{"cmd":"signtool","args":["sign","%1"]}')
        self.assertEqual(structured.returncode, 0, structured.stderr)
        self.assertEqual(structured.stdout.strip(), "object")

    def test_resolve_sign_command_rejects_bad_input(self) -> None:
        bad = [
            "signtool sign",  # no placeholder
            '{"cmd":"signtool","args":["sign"]}',  # no placeholder in args
            '{"cmd":"signtool","args":"sign %1"}',  # scalar args
            '{"cmd":"","args":["%1"]}',  # empty cmd
            '{"cmd":"signtool"',  # broken JSON
        ]
        for raw in bad:
            with self.subTest(raw=raw):
                result = self.resolve(raw)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("BBB_SIGN_COMMAND", result.stderr)

    def test_verifies_signature_and_supports_defender_scan(self) -> None:
        text = self.SCRIPT.read_text(encoding="utf-8")
        self.assertIn("Get-AuthenticodeSignature", text)
        self.assertIn("[switch]$Scan", text)
        self.assertIn("MpCmdRun.exe", text)
        self.assertIn("-DisableRemediation", text)


class NsisHookSyntax(unittest.TestCase):
    def test_messagebox_sd_option_follows_the_text(self) -> None:
        # makensis requires `MessageBox <flags> "text" /SD <id>`; `/SD` before the text
        # fails with "could not resolve label".
        nsis_dir = check_versions.ROOT / "crates" / "app" / "nsis"
        files = sorted([*nsis_dir.glob("*.nsh"), *nsis_dir.glob("*.nsi")])
        self.assertTrue(files, "no NSIS scripts found")
        bad = []
        for path in files:
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if re.match(r"\s*MessageBox\s.*\s/SD\s+\w+\s+[\"'`]", line):
                    bad.append(f"{path.name}:{number}")
        self.assertEqual(bad, [], "MessageBox /SD must come after the message text")


class InstallerMetadata(unittest.TestCase):
    APP_DIR = Path(__file__).resolve().parent.parent / "crates" / "app"

    def test_tauri_conf_installer_metadata(self) -> None:
        conf = json.loads((self.APP_DIR / "tauri.conf.json").read_text(encoding="utf-8"))
        bundle = conf["bundle"]
        self.assertEqual(bundle["homepage"], "https://github.com/Radek-Wojcik/blah-blah-bot")
        windows = bundle["windows"]
        self.assertEqual(windows["webviewInstallMode"], {"type": "skip"})
        nsis = windows["nsis"]
        self.assertEqual(nsis["compression"], "zlib")
        self.assertEqual(nsis["installerIcon"], "icons/icon.ico")
        self.assertEqual(nsis["uninstallerIcon"], "icons/icon.ico")
        self.assertEqual(nsis["template"], "nsis/installer.nsi")
        self.assertEqual(nsis["installerHooks"], "nsis/hooks.nsh")

    def test_cargo_winres_metadata_is_ascii(self) -> None:
        cargo = (self.APP_DIR / "Cargo.toml").read_text(encoding="utf-8")
        match = re.search(r"\[package\.metadata\.tauri-winres\]\s*(.*?)(?:\n\[|\Z)", cargo, re.S)
        self.assertIsNotNone(match, "missing [package.metadata.tauri-winres] section")
        section = match.group(1)
        self.assertIn('OriginalFilename = "app.exe"', section)
        self.assertIn('InternalName = "app"', section)
        self.assertIn("Comments =", section)
        self.assertTrue(section.isascii(), "tauri-winres metadata must be ASCII")

    def test_nsis_hooks_and_template(self) -> None:
        hooks = (self.APP_DIR / "nsis" / "hooks.nsh").read_text(encoding="utf-8")
        for key in ("CompanyName", "InternalName", "OriginalFilename", "Comments"):
            self.assertIn(f'VIAddVersionKey "{key}"', hooks)
        self.assertIn("Function VerifyWritableInstDir", hooks)
        self.assertIn("!macro NSIS_HOOK_PREINSTALL", hooks)
        self.assertIn("Call VerifyWritableInstDir", hooks)
        self.assertIn("Var /GLOBAL VerifiedInstDir", hooks)
        self.assertIn("!macro NSIS_HOOK_PREUNINSTALL", hooks)
        pre_uninst = hooks.split("NSIS_HOOK_PREUNINSTALL")[1].split("!macroend")[0]
        self.assertIn('IfFileExists "$INSTDIR\\${MAINBINARYNAME}.exe"', pre_uninst)
        self.assertIn('IfFileExists "$INSTDIR\\uninstall.exe"', pre_uninst)
        self.assertIn("StrCpy $VerifiedInstDir 1", pre_uninst)
        self.assertIn("!macro NSIS_HOOK_POSTUNINSTALL", hooks)
        post_uninst = hooks.split("NSIS_HOOK_POSTUNINSTALL")[1]
        self.assertIn("${If} $UpdateMode <> 1", post_uninst)
        self.assertIn("${If} $VerifiedInstDir = 1", post_uninst)
        self.assertIn('${AndIf} $INSTDIR != ""', post_uninst)
        # Never recursively remove $INSTDIR itself (protects shared folders like Program Files).
        self.assertIsNone(
            re.search(r'RMDir\s+(?:/REBOOTOK\s+)?/r(?:\s+/REBOOTOK)?\s+"?\$INSTDIR"?(?:\s|$)', post_uninst, re.I),
            "hooks.nsh must not run RMDir /r on $INSTDIR itself",
        )
        self.assertIn('RMDir /r /REBOOTOK "$INSTDIR\worker"', post_uninst)
        for subdir in ("schemas", "bin", "resources"):
            self.assertIn(f'RMDir /REBOOTOK "$INSTDIR\{subdir}"', post_uninst)
            self.assertNotIn(f'RMDir /r /REBOOTOK "$INSTDIR\{subdir}"', post_uninst)
        self.assertIn('RMDir /REBOOTOK "$INSTDIR"', post_uninst)
        self.assertIn('DeleteRegValue SHCTX "${MANUPRODUCTKEY}" ""', hooks)
        self.assertIn('DeleteRegKey /ifempty SHCTX "${MANUPRODUCTKEY}"', hooks)
        self.assertIn('DeleteRegKey /ifempty SHCTX "${MANUKEY}"', hooks)
        self.assertNotIn("HKCU", hooks)
        # Desktop shortcut must be controlled by the finish-page checkbox in installer.nsi,
        # never created unconditionally in NSIS_HOOK_POSTINSTALL.
        self.assertNotIn("CreateShortcut", hooks)

        template = (self.APP_DIR / "nsis" / "installer.nsi").read_text(encoding="utf-8")
        self.assertRegex(
            template,
            r"!define\s+MUI_PAGE_CUSTOMFUNCTION_LEAVE\s+VerifyWritableInstDir\s*\r?\n!insertmacro\s+MUI_PAGE_DIRECTORY",
        )
        self.assertIn("!define MUI_FINISHPAGE_SHOWREADME", template)
        self.assertIn('!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"', template)
        self.assertIn(
            "!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateOrUpdateDesktopShortcut",
            template,
        )
        self.assertNotIn("MUI_FINISHPAGE_SHOWREADME_NOTCHECKED", template)

        # Function body for CreateOrUpdateDesktopShortcut must exist and create the exact .lnk name.
        fn_match = re.search(
            r"Function\s+CreateOrUpdateDesktopShortcut\b(.*?)FunctionEnd",
            template,
            re.S,
        )
        self.assertIsNotNone(fn_match, "CreateOrUpdateDesktopShortcut function body must exist")
        create_body = fn_match.group(1)
        lnk_match = re.search(r'CreateShortcut\s+"([^"]+)"', create_body)
        self.assertIsNotNone(lnk_match, "CreateOrUpdateDesktopShortcut must call CreateShortcut")
        desktop_lnk = lnk_match.group(1)
        self.assertEqual(desktop_lnk, r"$DESKTOP\${PRODUCTNAME}.lnk")

        # Uninstaller (both template Section Uninstall and hooks.nsh post-uninstall) must delete
        # the exact same .lnk name, and hooks.nsh must set SetShellVarContext before deleting it.
        uninst_section = template.split("Section Uninstall", 1)[1].split("SectionEnd", 1)[0]
        self.assertIn(f'Delete "{desktop_lnk}"', uninst_section)
        self.assertIn(f'Delete "{desktop_lnk}"', post_uninst)
        self.assertNotIn('Delete "$DESKTOP\\Blah Blah Bot.lnk"', post_uninst)
        self.assertRegex(
            post_uninst,
            r"(?s)SetShellVarContext\s+current.*?" + re.escape(f'Delete "{desktop_lnk}"'),
            "hooks.nsh must set SetShellVarContext before deleting the desktop shortcut",
        )
        self.assertRegex(
            post_uninst,
            r"SetShellVarContext\s+all",
            "hooks.nsh must also handle perMachine SetShellVarContext all",
        )

        # Silent install (/S) skips MUI pages: keep/update the shortcut only if it already existed.
        install_section = template.split("Section Install", 1)[1].split("SectionEnd", 1)[0]
        self.assertRegex(
            install_section,
            r"\$\{If\}\s+\$\{Silent\}\s*\r?\n\s*IfFileExists\s+\""
            + re.escape(desktop_lnk)
            + r"\"\s+0\s+\+2\s*\r?\n\s*Call\s+CreateOrUpdateDesktopShortcut",
            "silent install (/S) must only update an existing desktop shortcut, not create a new one",
        )

        # On update/reinstall, unticking the finish-page checkbox must remove an existing shortcut.
        self.assertRegex(
            template,
            r"!define\s+MUI_PAGE_CUSTOMFUNCTION_LEAVE\s+FinishPageLeave\s*\r?\n!insertmacro\s+MUI_PAGE_FINISH",
        )
        leave_match = re.search(r"Function\s+FinishPageLeave\b(.*?)FunctionEnd", template, re.S)
        self.assertIsNotNone(leave_match, "FinishPageLeave function body must exist")
        leave_body = leave_match.group(1)
        self.assertIn("$mui.FinishPage.ShowReadme", leave_body)
        self.assertIn("!insertmacro SetContext", leave_body)
        self.assertIn(f'Delete "{desktop_lnk}"', leave_body)


class UpgradeInPlace(unittest.TestCase):
    """An installed uninstaller cannot be changed, so an upgrade must never start it."""

    TEMPLATE = (
        Path(__file__).resolve().parent.parent / "crates" / "app" / "nsis" / "installer.nsi"
    ).read_text(encoding="utf-8")

    def function(self, name: str) -> str:
        match = re.search(rf"^Function {name}\r?$(.*?)^FunctionEnd", self.TEMPLATE, re.M | re.S)
        self.assertIsNotNone(match, f"missing Function {name}")
        return match.group(1)

    def test_upgrade_skips_the_reinstall_page_and_the_old_uninstaller(self) -> None:
        body = self.function("PageReinstall")
        upgrade = re.search(
            r"\$\{If\} \$R0 = 1\s+\$\{AndIf\} \$WixMode = 0\s+"
            r"StrCpy \$UpgradeInPlace 1\s+Abort\s+\$\{EndIf\}",
            body,
        )
        self.assertIsNotNone(upgrade, "an NSIS upgrade must leave the reinstall page")
        compared = body.index("SemverCompare")
        # Before the page is built and before the passive mode calls the leave function.
        self.assertLess(compared, upgrade.start())
        self.assertLess(upgrade.end(), body.index("Call PageLeaveReinstall"))
        self.assertLess(upgrade.end(), body.index("nsDialogs::Create"))

    def test_upgrade_keeps_the_install_folder(self) -> None:
        self.assertRegex(
            self.TEMPLATE,
            r"!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipDirectoryPage\s+"
            r"!define MUI_PAGE_CUSTOMFUNCTION_LEAVE VerifyWritableInstDir\s+"
            r"!insertmacro MUI_PAGE_DIRECTORY",
        )
        body = self.function("SkipDirectoryPage")
        self.assertIn("Call SkipIfPassive", body)
        self.assertIn("${If} $UpgradeInPlace = 1", body)


class InstallerContentCheck(unittest.TestCase):
    """The secret and absolute-path patterns of build-installer.ps1, run with Python re."""

    SCRIPT = (Path(__file__).resolve().parent / "build-installer.ps1").read_text(encoding="utf-8")

    @classmethod
    def pattern(cls, name: str) -> str:
        m = re.search(r"^\s*(?:\$%s|\"%s\")\s*=\s*'(.*)'\s*$" % (name, name), cls.SCRIPT, re.M)
        assert m, name
        return m.group(1)

    def flagged_key(self, text: str) -> bool:
        return re.search(self.pattern("private key"), text) is not None

    def flagged_path(self, text: str) -> bool:
        return re.search(self.pattern("AbsolutePath"), text) is not None

    @staticmethod
    def guard(word: str, kind: str = "") -> str:
        # Built from parts so secret scanners do not mistake the test data for a key.
        return "-" * 5 + word + " " + kind + "PRIVATE" + " KEY" + "-" * 5

    BODY ="MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj"

    def test_real_pem_bodies_are_flagged(self) -> None:
        for kind in ("", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED "):
            head = self.guard("BEGIN", kind)
            self.assertTrue(self.flagged_key(f"{head}\n{self.BODY * 2}\n"), kind)
            self.assertTrue(self.flagged_key(f"{head}\r\n{self.BODY}\r\n{self.BODY}\r\n"), kind)
        legacy = self.guard("BEGIN", "RSA ") + "\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,AB\n\n"
        self.assertTrue(self.flagged_key(legacy + self.BODY * 2))

    def test_escaped_newlines_and_minimum_body_are_flagged(self) -> None:
        head = self.guard("BEGIN")
        backslash_n = chr(92) + "n"  # a literal backslash and n, as in JSON-embedded keys
        escaped = head + backslash_n + self.BODY + backslash_n + self.BODY + backslash_n
        self.assertTrue(self.flagged_key(escaped))
        self.assertTrue(self.flagged_key(head + chr(10) + self.BODY))  # exactly 64 base64 characters
        self.assertFalse(self.flagged_key(head + chr(10) + self.BODY[:40]))

    def test_header_followed_by_long_noise_does_not_backtrack(self) -> None:
        import time

        noise = self.guard("BEGIN") + "ab:" * 30000
        start = time.monotonic()
        self.assertFalse(self.flagged_key(noise))
        self.assertLess(time.monotonic() - start, 5.0)

    def test_header_followed_by_many_newline_lines_does_not_backtrack(self) -> None:
        import time

        for line_break in (chr(13) + chr(10), chr(10) * 2, chr(92) + "n"):
            noise = self.guard("BEGIN") + ("ab:" + line_break) * 20000
            start = time.monotonic()
            self.assertFalse(self.flagged_key(noise))
            self.assertLess(time.monotonic() - start, 5.0)

    def test_encrypted_legacy_header_with_escaped_newlines_is_flagged(self) -> None:
        bs_n = chr(92) + "n"
        text = (self.guard("BEGIN", "RSA ") + bs_n + "Proc-Type: 4,ENCRYPTED" + bs_n
                + "DEK-Info: AES-128-CBC,AB" + bs_n + bs_n + self.BODY * 2)
        self.assertTrue(self.flagged_key(text))

    def test_bare_header_in_error_text_is_not_flagged(self) -> None:
        text = f"expected '{self.guard('BEGIN')}' and '{self.guard('END')}' PEM guards"
        self.assertFalse(self.flagged_key(text))
        self.assertFalse(self.flagged_key(self.guard("BEGIN")))
        self.assertFalse(self.flagged_key(self.guard("BEGIN") + "\n" + self.guard("END")))

    def test_real_user_paths_are_flagged(self) -> None:
        for path in (
            r"C:\Users\someone\project\x.rs",
            "c:/users/someone/x",
            "/home/someone/src/x.rs",
            "/Users/someone/src/x.rs",
            "/home/me/x",
        ):
            self.assertTrue(self.flagged_path(path), path)

    def test_notion_api_path_is_not_flagged(self) -> None:
        self.assertFalse(self.flagged_path("/users/me/bot/workspace_name"))
        self.assertFalse(self.flagged_path("/users/me/"))
        self.assertTrue(self.flagged_path("/Users/me/x"))
        self.assertTrue(self.flagged_path("/users/me/bot /home/someone/x"))
        self.assertTrue(self.flagged_path("/users/meg/x"))


if __name__ == "__main__":
    unittest.main()
