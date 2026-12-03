use std::{
    fs, io,
    path::{Path, PathBuf},
};

use super::StartupState;

pub(super) struct Launch {
    pub(super) binary: PathBuf,
    pub(super) extract_and_run: bool,
}

pub(super) fn launch_binary(
    executable: &Path,
    appdir: Option<&Path>,
    appimage: Option<&Path>,
) -> io::Result<Launch> {
    let mount = executable.ancestors().find(|path| {
        path.file_name().is_some_and(|name| {
            name.as_encoded_bytes().starts_with(b".mount_")
                || name.as_encoded_bytes().starts_with(b"appimage_extracted_")
        })
    });
    match mount {
        None => Ok(Launch {
            binary: executable.to_path_buf(),
            extract_and_run: false,
        }),
        Some(mount) if appdir == Some(mount) => appimage
            .map(|binary| Launch {
                binary: binary.to_path_buf(),
                extract_and_run: mount.file_name().is_some_and(|name| {
                    name.as_encoded_bytes().starts_with(b"appimage_extracted_")
                }),
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing AppImage path")),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid AppImage directory",
        )),
    }
}

pub(super) fn config_dir(xdg: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    xdg.filter(|path| path.is_absolute())
        .map(Path::to_path_buf)
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        })
}

pub(super) fn entry_content(launch: &Launch) -> io::Result<String> {
    let binary = &launch.binary;
    let path = binary.to_str().filter(|path| {
        binary.is_absolute()
            && !path
                .chars()
                .any(|c| c.is_control() || matches!(c, '%' | '\\' | '"' | '\'' | '$' | '`' | '='))
    });
    let path = path.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "incompatible executable path")
    })?;
    if !fs::metadata(binary)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable is not a regular file",
        ));
    }
    let extract = if launch.extract_and_run {
        " --appimage-extract-and-run"
    } else {
        ""
    };
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Peppy\nExec=\"{path}\"{extract} --login\n"
    ))
}

pub(super) fn enable(entry: &Path, launch: &Launch) -> io::Result<()> {
    let content = entry_content(launch)?;
    let parent = entry
        .parent()
        .ok_or_else(|| io::Error::other("entry has no parent"))?;
    fs::create_dir_all(parent)?;
    crate::fsutil::write_private_atomic(entry, content.as_bytes())
}

pub(super) fn disable(entry: &Path) -> io::Result<()> {
    match fs::remove_file(entry) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn status(entry: &Path) -> StartupState {
    let metadata = match fs::metadata(entry) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return StartupState::Off,
        Err(_) => return StartupState::Unavailable,
    };
    if !metadata.is_file() {
        return StartupState::Unavailable;
    }
    let bytes = match fs::read(entry) {
        Ok(bytes) => bytes,
        Err(_) => return StartupState::Unavailable,
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return StartupState::Off;
    };
    let mut in_entry = false;
    let mut application = false;
    let mut exec = false;
    let mut disabled = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry {
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim();
                match key.trim() {
                    "Type" => application = value == "Application",
                    "Exec" => exec = !value.is_empty(),
                    "Hidden" => disabled |= value.eq_ignore_ascii_case("true"),
                    "X-GNOME-Autostart-enabled" => disabled |= value.eq_ignore_ascii_case("false"),
                    _ => {}
                }
            }
        }
    }
    if application && exec && !disabled {
        StartupState::On
    } else {
        StartupState::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login_item::StartupState;
    use std::{fs, path::Path};

    fn direct(binary: &Path) -> Launch {
        Launch {
            binary: binary.to_path_buf(),
            extract_and_run: false,
        }
    }

    #[test]
    fn registration_round_trip_and_external_flags() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("Peppy (é)");
        fs::write(&binary, "").unwrap();
        let entry = dir.path().join("autostart/peppy.desktop");
        assert_eq!(status(&entry), StartupState::Off);
        enable(&entry, &direct(&binary)).unwrap();
        let text = fs::read_to_string(&entry).unwrap();
        assert!(text.contains(&format!("Exec=\"{}\" --login\n", binary.display())));
        assert_eq!(status(&entry), StartupState::On);
        fs::write(&entry, format!("{text}Hidden=true\n")).unwrap();
        assert_eq!(status(&entry), StartupState::Off);
        fs::write(&entry, format!("{text}X-GNOME-Autostart-enabled=false\n")).unwrap();
        assert_eq!(status(&entry), StartupState::Off);
        fs::write(&entry, "[Desktop Entry]\nType=Application\nExec= \n").unwrap();
        assert_eq!(status(&entry), StartupState::Off);
        fs::write(&entry, "[Other]\nType=Application\nExec=old\n").unwrap();
        assert_eq!(status(&entry), StartupState::Off);
        disable(&entry).unwrap();
        disable(&entry).unwrap();
        assert_eq!(status(&entry), StartupState::Off);
        fs::create_dir(&entry).unwrap();
        assert_eq!(status(&entry), StartupState::Unavailable);
    }

    #[test]
    fn validates_executable_paths() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("Peppy (é)");
        fs::write(&good, "").unwrap();
        assert!(entry_content(&direct(&good)).is_ok());
        assert!(entry_content(&direct(Path::new("relative"))).is_err());
        assert!(entry_content(&direct(&dir.path().join("missing"))).is_err());
        assert!(entry_content(&direct(dir.path())).is_err());
        for bad in ['%', '\\', '"', '\'', '$', '`', '=', '\n'] {
            let path = dir.path().join(format!("bad{bad}path"));
            fs::write(&path, "").unwrap();
            assert!(entry_content(&direct(&path)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn selects_image_only_for_matching_temporary_mount() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let installed = root.join("usr/bin/peppy");
        let mount = root.join(".mount_peppy123");
        let mounted = mount.join("usr/bin/peppy");
        let extracted = root.join("appimage_extracted_123");
        let image = root.join("Peppy.AppImage");
        assert_eq!(
            launch_binary(&installed, Some(&mount), Some(&image))
                .unwrap()
                .binary,
            installed
        );
        assert_eq!(
            launch_binary(&installed, Some(Path::new("/")), Some(&image))
                .unwrap()
                .binary,
            installed
        );
        assert_eq!(
            launch_binary(&mounted, Some(&mount), Some(&image))
                .unwrap()
                .binary,
            image
        );
        assert!(launch_binary(&mounted, None, Some(&image)).is_err());
        assert!(launch_binary(&mounted, Some(Path::new("/")), Some(&image)).is_err());
        assert!(launch_binary(&mounted, Some(&mount), None).is_err());
        assert_eq!(
            launch_binary(&extracted.join("AppRun"), Some(&extracted), Some(&image))
                .unwrap()
                .binary,
            image
        );
    }

    #[test]
    fn serializes_installed_fuse_and_extract_modes() {
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let image = root.join("Péppy.AppImage");
        fs::write(&image, "").unwrap();
        let mount = root.join(std::ffi::OsStr::from_bytes(b".mount_P\xc3"));
        let extracted = root.join("appimage_extracted_123");
        let installed = launch_binary(&image, Some(&mount), Some(&image)).unwrap();
        let fuse = launch_binary(&mount.join("usr/bin/peppy"), Some(&mount), Some(&image)).unwrap();
        let extract = launch_binary(
            &extracted.join("usr/bin/peppy"),
            Some(&extracted),
            Some(&image),
        )
        .unwrap();
        for launch in [&installed, &fuse] {
            assert_eq!(
                entry_content(launch).unwrap(),
                format!(
                    "[Desktop Entry]\nType=Application\nName=Peppy\nExec=\"{}\" --login\n",
                    image.display()
                )
            );
        }
        assert_eq!(entry_content(&extract).unwrap(), format!("[Desktop Entry]\nType=Application\nName=Peppy\nExec=\"{}\" --appimage-extract-and-run --login\n", image.display()));
        assert!(launch_binary(&mount.join("usr/bin/peppy"), None, Some(&image)).is_err());
    }

    #[test]
    fn selects_absolute_xdg_or_home_without_environment_mutation() {
        assert_eq!(
            config_dir(Some(Path::new("/custom")), Some(Path::new("/home/user"))),
            Some(Path::new("/custom").to_path_buf())
        );
        assert_eq!(
            config_dir(Some(Path::new("relative")), Some(Path::new("/home/user"))),
            Some(Path::new("/home/user/.config").to_path_buf())
        );
        assert_eq!(config_dir(None, None), None);
    }
}
