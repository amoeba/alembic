//! Locates cork.exe, the helper that launches and injects into the game client.

use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

/// The target cork is built for. It must be 32-bit to inject into acclient.exe.
const CORK_TARGET: &str = if cfg!(all(target_os = "windows", target_env = "msvc")) {
    "i686-pc-windows-msvc"
} else {
    "i686-pc-windows-gnu"
};

/// Find the cork.exe that goes with the running executable.
pub fn find_cork() -> Result<PathBuf, Error> {
    let mut exe = std::env::current_exe()?;
    // Follow symlinks so that a linked `alembic` still finds the cork.exe
    // installed beside the real file. Skipped on Windows, where canonicalize
    // returns `\\?\` paths.
    if !cfg!(windows) {
        exe = exe.canonicalize()?;
    }
    find_cork_for(&exe).ok_or_else(|| {
        Error::new(
            ErrorKind::NotFound,
            format!(
                "cork.exe not found. Expected it next to {} or in target/{CORK_TARGET}/[debug|release]/. \
                 Try: cargo xtask build",
                exe.display()
            ),
        )
    })
}

fn find_cork_for(exe: &Path) -> Option<PathBuf> {
    let mut dir = exe.parent()?;

    // In a macOS app, look beside the app
    if dir.ends_with("Contents/MacOS") {
        dir = dir.ancestors().nth(3)?;
    }

    // Installed: next to the executable
    let mut candidates = vec![dir.join("cork.exe")];

    // Development: if we're target/debug/alembic, look for
    // target/<cork target>/debug/cork.exe, then the other build type
    if let (Some(target_dir), Some(build_type)) = (dir.parent(), dir.file_name()) {
        let other_type = if build_type == "debug" {
            "release"
        } else {
            "debug"
        };
        let cork_dir = target_dir.join(CORK_TARGET);
        candidates.push(cork_dir.join(build_type).join("cork.exe"));
        candidates.push(cork_dir.join(other_type).join("cork.exe"));
    }

    candidates.into_iter().find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    #[test]
    fn finds_cork_in_order_of_preference() {
        let root = std::env::temp_dir().join(format!("alembic-cork-{}", std::process::id()));
        let exe = root.join("debug").join("alembic");
        let bundled = root.join("debug/Alembic.app/Contents/MacOS/Alembic");
        let release = root.join(CORK_TARGET).join("release").join("cork.exe");
        let debug = root.join(CORK_TARGET).join("debug").join("cork.exe");
        let beside = root.join("debug").join("cork.exe");

        assert_eq!(find_cork_for(&exe), None);
        for cork in [release, debug, beside] {
            touch(&cork);
            assert_eq!(find_cork_for(&exe), Some(cork.clone()));
            assert_eq!(find_cork_for(&bundled), Some(cork));
        }

        fs::remove_dir_all(root).unwrap();
    }
}
