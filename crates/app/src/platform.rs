//! What differs between Windows and Linux in where things are and what they are called.

use std::path::{Path, PathBuf};

#[cfg(not(windows))]
pub use imp::documents_dir;
pub use imp::{
    llama_install_dirs, model_store_dirs, system_folders, ABSOLUTE_PATH_HINT, LLAMA_INSTALL_HINT,
    SYSTEM_LABEL,
};

/// The file name of a program.
pub fn exe_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

/// The home folder of the user; `None` when the system names none.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(imp::HOME_VAR)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Where recordings go unless the settings name another folder. `documents` is the folder the
/// system names; a Linux desktop may name none.
pub fn default_recordings_dir(documents: Option<PathBuf>) -> Option<PathBuf> {
    #[cfg(not(windows))]
    let documents = documents.or_else(|| home_dir().map(|home| documents_dir(&home)));
    documents.map(|dir| dir.join("BlahBlahBot").join("recordings"))
}

#[cfg(windows)]
mod imp {
    use super::*;

    pub(super) const HOME_VAR: &str = "USERPROFILE";

    pub const ABSOLUTE_PATH_HINT: &str = "start with a drive letter";
    pub const LLAMA_INSTALL_HINT: &str = "Install llama.cpp (for example with winget install ggml.LlamaCpp), then detect it in the setup or enter the path to llama-server.exe.";
    /// How messages call the folders of the operating system.
    pub const SYSTEM_LABEL: &str = "Windows";

    /// Folders beyond the `PATH` where llama-server is installed. The Windows ones are under
    /// Local AppData and looked up where they are used.
    pub fn llama_install_dirs(_home: Option<&Path>) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Model stores that are not under a folder searched anyway.
    pub fn model_store_dirs(_home: Option<&Path>) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The Windows folder and application data.
    pub fn system_folders() -> Vec<PathBuf> {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let mut folders: Vec<PathBuf> = [var("SystemRoot"), var("APPDATA"), var("ProgramData")]
            .into_iter()
            .flatten()
            .collect();
        // The whole `AppData` folder, with `Local` and `LocalLow`.
        folders.extend(var("LOCALAPPDATA").and_then(|p| p.parent().map(Path::to_path_buf)));
        folders
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(super) const HOME_VAR: &str = "HOME";

    pub const ABSOLUTE_PATH_HINT: &str = "start with /";
    pub const LLAMA_INSTALL_HINT: &str = "Download llama-server in the setup, or install llama.cpp yourself, then detect it in the setup or enter the path to llama-server.";
    /// How messages call the folders of the operating system.
    pub const SYSTEM_LABEL: &str = "system";

    /// Where llama-server is installed by hand; a desktop session may not have these on `PATH`.
    const SYSTEM_LLAMA_DIRS: &[&str] = &["/usr/local/bin", "/opt/llama.cpp", "/opt/llama.cpp/bin"];
    const HOME_LLAMA_DIRS: &[&str] = &[".local/bin", "llama.cpp", "llama.cpp/build/bin"];

    /// Where the Ollama service keeps its models.
    const SYSTEM_OLLAMA_MODELS: &str = "/usr/share/ollama/.ollama/models";
    const HOME_MODEL_DIRS: &[&str] = &[".ollama/models", ".cache/llama.cpp"];

    /// `/var` is listed with its parts: where the home folder lies under it (`/var/home`),
    /// the whole of it is left out of the list and the parts still count. `/run` stays open,
    /// as removable disks are mounted under `/run/media`.
    const SYSTEM_FOLDERS: &[&str] = &[
        "/bin",
        "/boot",
        "/dev",
        "/etc",
        "/lib",
        "/lib64",
        "/opt",
        "/proc",
        "/root",
        "/run/user",
        "/sbin",
        "/sys",
        "/usr",
        "/var",
        "/var/cache",
        "/var/lib",
        "/var/log",
        "/var/spool",
    ];
    /// Settings, application data, caches and keys in the home folder.
    const HOME_PRIVATE_DIRS: &[&str] = &[
        ".aws",
        ".cache",
        ".config",
        ".docker",
        ".gnupg",
        ".kube",
        ".local/share",
        ".local/state",
        ".mozilla",
        ".password-store",
        ".pki",
        ".ssh",
        ".thunderbird",
        ".var",
        "snap",
    ];
    /// Variables that move some of them elsewhere.
    const PRIVATE_DIR_VARS: &[&str] = &[
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
    ];

    const USER_DIRS_FILE: &str = "user-dirs.dirs";
    const DOCUMENTS_KEY: &str = "XDG_DOCUMENTS_DIR=";

    fn under(home: Option<&Path>, names: &[&str]) -> Vec<PathBuf> {
        home.map(|h| names.iter().map(|n| h.join(n)).collect())
            .unwrap_or_default()
    }

    pub fn llama_install_dirs(home: Option<&Path>) -> Vec<PathBuf> {
        let mut dirs = under(home, HOME_LLAMA_DIRS);
        dirs.extend(SYSTEM_LLAMA_DIRS.iter().map(PathBuf::from));
        dirs
    }

    pub fn model_store_dirs(home: Option<&Path>) -> Vec<PathBuf> {
        let mut dirs = under(home, HOME_MODEL_DIRS);
        dirs.push(PathBuf::from(SYSTEM_OLLAMA_MODELS));
        dirs
    }

    pub fn system_folders() -> Vec<PathBuf> {
        let moved = PRIVATE_DIR_VARS
            .iter()
            .filter_map(|name| std::env::var_os(name).map(PathBuf::from))
            .filter(|p| p.is_absolute());
        system_folders_for(super::home_dir().as_deref(), moved)
    }

    /// Never a folder the home folder lies in: that would refuse everything of the user.
    pub(super) fn system_folders_for(
        home: Option<&Path>,
        moved: impl IntoIterator<Item = PathBuf>,
    ) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = SYSTEM_FOLDERS.iter().map(PathBuf::from).collect();
        folders.extend(under(home, HOME_PRIVATE_DIRS));
        folders.extend(moved);
        if let Some(home) = home {
            let real = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
            folders.retain(|f| !home.starts_with(f) && !real.starts_with(f));
        }
        folders
    }

    /// The Documents folder the desktop names (XDG, often translated), else `~/Documents`.
    pub fn documents_dir(home: &Path) -> PathBuf {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        std::fs::read_to_string(config.join(USER_DIRS_FILE))
            .ok()
            .and_then(|text| documents_from(&text, home))
            .unwrap_or_else(|| home.join("Documents"))
    }

    /// The entry of `user-dirs.dirs`: `"$HOME/..."` or an absolute path. The home folder
    /// itself means that there is no such folder.
    pub(super) fn documents_from(text: &str, home: &Path) -> Option<PathBuf> {
        let value = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix(DOCUMENTS_KEY))
            .next_back()?
            .strip_prefix('"')?
            .strip_suffix('"')?;
        let path = match value.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(value),
        };
        (path.is_absolute() && path != home).then_some(path)
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::imp::{documents_from, system_folders_for};
    use super::*;

    #[test]
    fn the_documents_folder_is_read_from_user_dirs() {
        let home = Path::new("/home/ala");
        let read = |line: &str| documents_from(line, home);
        assert_eq!(
            read("# comment\nXDG_DOCUMENTS_DIR=\"$HOME/Dokumenty\"\n"),
            Some(PathBuf::from("/home/ala/Dokumenty"))
        );
        assert_eq!(
            read("XDG_DOCUMENTS_DIR=\"/mnt/data/docs\""),
            Some(PathBuf::from("/mnt/data/docs"))
        );
        for unset in [
            "XDG_DOCUMENTS_DIR=\"$HOME/\"",
            "XDG_DOCUMENTS_DIR=\"relative\"",
            "XDG_DOCUMENTS_DIR=$HOME/x",
            "XDG_MUSIC_DIR=\"$HOME/Music\"",
        ] {
            assert_eq!(read(unset), None, "{unset}");
        }
    }

    #[test]
    fn system_and_private_folders_are_listed_but_never_one_around_the_home_folder() {
        let listed = system_folders_for(Some(Path::new("/home/ala")), [PathBuf::from("/data/cfg")]);
        for folder in [
            "/etc",
            "/proc",
            "/sys",
            "/dev",
            "/boot",
            "/usr",
            "/var",
            "/root",
            "/home/ala/.config",
            "/home/ala/.local/share",
            "/home/ala/.ssh",
            "/data/cfg",
        ] {
            assert!(listed.contains(&PathBuf::from(folder)), "{folder}");
        }
        for open in [
            "/home/ala",
            "/home/ala/Documents",
            "/mnt",
            "/media",
            "/run/media",
        ] {
            assert!(
                !listed.iter().any(|f| Path::new(open).starts_with(f)),
                "{open}"
            );
        }
        let silverblue = system_folders_for(Some(Path::new("/var/home/ala")), []);
        assert!(!silverblue.contains(&PathBuf::from("/var")));
        assert!(silverblue.contains(&PathBuf::from("/var/lib")));
    }

    #[test]
    fn linux_looks_for_llama_server_and_models_in_the_usual_places() {
        let home = Path::new("/home/ala");
        let llama = llama_install_dirs(Some(home));
        for dir in ["/home/ala/.local/bin", "/usr/local/bin", "/opt/llama.cpp"] {
            assert!(llama.contains(&PathBuf::from(dir)), "{dir}");
        }
        let models = model_store_dirs(Some(home));
        for dir in [
            "/home/ala/.ollama/models",
            "/usr/share/ollama/.ollama/models",
        ] {
            assert!(models.contains(&PathBuf::from(dir)), "{dir}");
        }
    }
}
