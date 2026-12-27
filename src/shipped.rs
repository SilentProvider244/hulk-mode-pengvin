//! The files Kerosene ships (its lists, locales, themes and pictures). The launcher puts them in
//! `data/` of the mod's package folder; Kerosene reads them, and writes its own settings, in
//! `.pengvin/data/Kerosene/`. They are copied there before the plug-in starts.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// A file every shipped `data/` folder has. A loose library's `mod_dir` is the mods folder
/// itself, where a `data/` folder would not be Kerosene's.
const MARKER: &str = "vehicles.txt";

/// The shipped files in the package folder `mod_dir`, if they are there.
pub fn folder(mod_dir: &Path) -> Option<PathBuf> {
    let data = mod_dir.join("data");
    (mod_dir.is_absolute() && data.join(MARKER).is_file()).then_some(data)
}

/// Copies the shipped files of `from` into `to`, replacing only those that differ, and returns
/// how many it wrote. Files in `to` that are not shipped (settings, bookmarks, the player's own
/// themes) are not touched.
pub fn install(from: &Path, to: &Path) -> io::Result<usize> {
    fs::create_dir_all(to)?;
    // As the host does for its data folders: never write through a link.
    if !to.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(format!("{} is not a folder", to.display())));
    }
    let mut written = 0;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            written += install(&entry.path(), &target)?;
        } else if kind.is_file() && !same(&entry.path(), &target)? {
            replace(&entry.path(), &target)?;
            written += 1;
        }
    }
    Ok(written)
}

fn same(from: &Path, to: &Path) -> io::Result<bool> {
    match to.symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.len() == from.metadata()?.len() => {
            Ok(fs::read(from)? == fs::read(to)?)
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Renames a finished copy over `to`, so a half-written file is never left under its name.
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let mut name = to.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    let copy = to.with_file_name(name);
    match fs::remove_file(&copy) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::copy(from, &copy)?;
    fs::rename(&copy, to).inspect_err(|_| {
        let _ = fs::remove_file(&copy);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("kerosene-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn shipped_files_replace_old_ones_and_the_players_own_stay() {
        let temp = TempDir::new("shipped");
        let (from, to) = (temp.0.join("package/data"), temp.0.join(".pengvin/data/Kerosene"));
        write(&from.join("vehicles.txt"), "new");
        write(&from.join("locales/en-US.ini"), "words");
        write(&from.join("peds.txt"), "same");
        write(&to.join("vehicles.txt"), "old");
        write(&to.join("peds.txt"), "same");
        write(&to.join("settings.ini"), "language=fr-FR");
        write(&to.join("themes/mine.ini"), "mine");

        assert_eq!(install(&from, &to).unwrap(), 2);

        for (file, text) in [
            ("vehicles.txt", "new"),
            ("locales/en-US.ini", "words"),
            ("peds.txt", "same"),
            ("settings.ini", "language=fr-FR"),
            ("themes/mine.ini", "mine"),
        ] {
            assert_eq!(fs::read_to_string(to.join(file)).unwrap(), text, "{file}");
        }
        assert!(!to.join("vehicles.txt.new").exists());
        assert_eq!(install(&from, &to).unwrap(), 0, "a second start writes nothing");
    }

    #[test]
    fn a_linked_data_folder_is_refused() {
        let temp = TempDir::new("linked");
        let (from, real, link) = (temp.0.join("data"), temp.0.join("real"), temp.0.join("link"));
        write(&from.join("vehicles.txt"), "new");
        fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(install(&from, &link).is_err());
        assert!(!real.join("vehicles.txt").exists());
    }

    #[test]
    fn only_a_package_with_kerosenes_lists_has_shipped_files() {
        let temp = TempDir::new("folder");
        write(&temp.0.join("data/other.txt"), "another mod's");
        assert_eq!(folder(&temp.0), None);
        write(&temp.0.join("data/vehicles.txt"), "list");
        assert_eq!(folder(&temp.0), Some(temp.0.join("data")));
        assert_eq!(folder(Path::new("")), None);
    }
}
