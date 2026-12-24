"""Which files of a source are read, and why the others are not."""

import os

import pytest

from bbb_worker.kb import contracts, walk


def _source(path, kind="folder", **more):
    return {"id": "s1", "path": str(path), "kind": kind, "index_only": False, "exclude": [], **more}


def _walk(source, forbidden=()):
    found, skipped = [], {}
    for item in walk.walk(source, forbidden=forbidden):
        if isinstance(item, walk.Found):
            found.append(item.file)
        else:
            skipped[item.file] = item.reason
    return found, skipped


def _make(root, *names):
    for name in names:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("x", "utf-8")


def test_secrets_win_over_extensions_and_tool_folders_are_left_out(tmp_path):
    secrets = [".env", ".env.local.txt", "a.pem", "b.KEY", "c.pfx", "id_rsa.txt"]
    secrets += ["Credentials.json", "secrets.yaml", "client_secret_1234.json", "token.json"]
    secrets += ["service-account-prod.json", "aws_credentials.csv", "secret.txt"]
    secrets += ["serviceAccountKey.json", "service_account.json", "secret.json", "tokens.json"]
    _make(tmp_path, *secrets, "readme.md", "sub/code.py", "photo.jpg", "~$draft.docx")
    _make(tmp_path, ".git/config.txt", "node_modules/a.js", ".ssh/config.txt")
    found, skipped = _walk(_source(tmp_path))
    assert found == ["readme.md", "sub/code.py"]
    assert {name for name, reason in skipped.items() if reason == "secret"} == {
        *secrets,
        ".ssh/",
    }
    assert skipped["photo.jpg"] == "unsupported"
    assert skipped[".git/"] == skipped["node_modules/"] == skipped["~$draft.docx"] == "ignored"


def test_a_secret_selected_as_a_single_file_stays_unread(tmp_path):
    _make(tmp_path, "credentials.txt")
    source = _source(tmp_path / "credentials.txt", kind="file")
    assert _walk(source) == ([], {"credentials.txt": "secret"})


def test_exclusions_and_limits(tmp_path, monkeypatch):
    _make(tmp_path, "old/a.txt", "keep/old/b.txt", "keep/c.txt", "big.txt")
    (tmp_path / "big.txt").write_text("x" * 20, "utf-8")
    monkeypatch.setattr(walk, "MAX_TEXT_BYTES", 10)
    found, skipped = _walk(_source(tmp_path, exclude=["Old", "keep\\c.txt"]))
    assert found == ["keep/old/b.txt"]
    assert skipped == {"old/": "excluded", "keep/c.txt": "excluded", "big.txt": "too_large"}
    monkeypatch.setattr(walk, "MAX_FILES", 1)
    with pytest.raises(walk.FileLimit):
        _walk(_source(tmp_path))


def test_an_exclusion_covers_a_single_file_source(tmp_path):
    _make(tmp_path, "notes.txt")
    path = tmp_path / "notes.txt"
    for entry in ("Notes.txt", str(path)):
        source = _source(path, kind="file", exclude=[entry])
        assert _walk(source) == ([], {"notes.txt": "excluded"})


def test_an_unreachable_source_is_not_an_empty_one(tmp_path):
    with pytest.raises(walk.SourceUnavailable):
        _walk(_source(tmp_path / "gone"))


def test_refused_roots(tmp_path):
    _make(tmp_path, "data/a.txt")
    refused = ([], {".": "ignored"})
    assert _walk(_source(tmp_path / "data"), forbidden=[tmp_path]) == refused
    assert _walk(_source(tmp_path.anchor)) == refused
    found, skipped = _walk(_source(tmp_path), forbidden=[tmp_path / "data"])
    assert (found, skipped) == ([], {"data/": "ignored"})


@pytest.mark.skipif(os.name != "nt", reason="junctions and cloud attributes are Windows")
def test_junctions_are_not_followed_and_cloud_files_not_opened(tmp_path, monkeypatch):
    import _winapi
    import ctypes

    _make(tmp_path, "outside/private.txt", "source/a.txt", "source/online.txt")
    _winapi.CreateJunction(str(tmp_path / "outside"), str(tmp_path / "source" / "link"))
    ctypes.windll.kernel32.SetFileAttributesW(str(tmp_path / "source" / "online.txt"), 0x1000)
    try:
        found, skipped = _walk(_source(tmp_path / "source"))
        assert found == ["a.txt"]
        assert skipped == {"link/": "link", "online.txt": "cloud_placeholder"}
        assert _walk(_source(tmp_path / "source" / "link")) == ([], {".": "link"})
        root = tmp_path / "source"
        assert walk.recheck(root, root / "link" / "private.txt") == "link"
    finally:
        os.rmdir(tmp_path / "source" / "link")


def test_skip_reasons_are_the_ones_of_the_contract():
    assert {"secret", "link", "too_large", "unsupported"} <= set(contracts.SKIP_REASONS)


def test_build_output_is_left_out_and_source_folders_with_the_same_names_stay(tmp_path):
    skipped = [
        "app/bin/Debug/app.txt",
        "app/obj/project.json",
        "dist/bundle.js",
        "build/CMakeCache.txt",
        "build/version.h",
        "out/main.js",
        "out/main.js.map",
        "target/debug/x.d",
        "Release/app.exe",
        "cmake-build-debug/a.txt",
        ".vs/settings.json",
    ]
    kept = [
        "crate/src/bin/tool.rs",
        "scripts/build/installer.ps1",
        "bin/cli.js",
        "docs/release/notes.md",
        "a/Artifacts/spec.pdf",
        "b/Build/assembly.docx",
        "a/Target/audience.md",
        "a/out/a.pdf",
        "a/src/bin/tool/main.rs",
        "a/build/scripts/x.py",
        "a/build/firmware.ino",
        "artifacts/publish/notes.txt",
    ]
    _make(tmp_path, *skipped, *kept)
    found, left = _walk(_source(tmp_path))
    assert sorted(found) == sorted(kept)
    assert set(left) == {
        "app/bin/",
        "app/obj/",
        "dist/",
        "build/",
        "out/",
        "target/",
        "Release/",
        "cmake-build-debug/",
        ".vs/",
    }
    assert set(left.values()) == {"ignored"}
    # A folder that the owner selects is read, whatever its name.
    assert _walk(_source(tmp_path / "dist"))[0] == ["bundle.js"]


def test_prefixed_secrets_and_secret_roots_are_not_read(tmp_path):
    secrets = ["app_secrets.yaml", "prod-secrets.json", "db_credentials.yaml", "oauth_token.json"]
    secrets += ["google_credentials.json", "auth_token.txt", "appsettings.Development.json"]
    secrets += ["local.settings.json", "google-services.json"]
    _make(tmp_path / "repo", *secrets, "design_tokens.json", "secret-santa.md")
    _make(tmp_path / "repo", ".docker/config.json", ".docker/daemon.json")
    found, skipped = _walk(_source(tmp_path / "repo"))
    assert found == ["design_tokens.json", "secret-santa.md", ".docker/daemon.json"]
    assert skipped == dict.fromkeys([*secrets, ".docker/config.json"], "secret")
    config = _source(tmp_path / "repo" / ".docker" / "config.json", kind="file")
    assert _walk(config) == ([], {"config.json": "secret"})
    _make(tmp_path, "secrets.d/a.txt")
    assert _walk(_source(tmp_path / "secrets.d")) == ([], {".": "secret"})


def test_publish_output_nested_under_artifacts_is_left_out(tmp_path):
    skipped = [
        "artifacts/publish/App.deps.json",
        "artifacts/publish/wwwroot/app.js",
        "src/artifacts/win-x64/stage/lib/native.dll",
        "src/artifacts/win-x64/stage/lib/native.xml",
        "tool/publish/Tool.runtimeconfig.json",
    ]
    kept = [
        "artifacts/design/notes.md",
        "artifacts/design/deep/er/plan.txt",
        "docs/publish/checklist.md",
        "lib/vendor/readme.md",
        "lib/vendor/driver.dll.md",
    ]
    _make(tmp_path, *skipped, *kept)
    found, left = _walk(_source(tmp_path))
    assert sorted(found) == sorted(kept)
    assert set(left) == {"artifacts/publish/", "src/artifacts/win-x64/stage/lib/", "tool/publish/"}


@pytest.mark.skipif(os.name != "nt", reason="junctions are Windows")
def test_a_link_above_the_source_is_seen_again_before_reading(tmp_path):
    import _winapi

    _make(tmp_path, "real/source/a.txt")
    _winapi.CreateJunction(str(tmp_path / "real"), str(tmp_path / "linked"))
    try:
        root = tmp_path / "linked" / "source"
        assert walk.recheck(root, root / "a.txt") == "link"
    finally:
        os.rmdir(tmp_path / "linked")


def test_a_short_folder_name_does_not_hide_a_secret_from_the_recheck(tmp_path, monkeypatch):
    _make(tmp_path, "DOCKER~1/config.json")
    real = os.path.realpath
    monkeypatch.setattr(os.path, "realpath", lambda p: real(p).replace("DOCKER~1", ".docker"))
    path = tmp_path / "DOCKER~1" / "config.json"
    assert walk.recheck(tmp_path, path) == "secret"
