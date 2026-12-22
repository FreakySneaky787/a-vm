// SPDX-License-Identifier: Apache-2.0

//! Which boot loader a live ISO starts with, and where its kernel line is
//! (ISO templates, slice 2). Read once when the template is made, from the
//! ISO's own configuration files ([`crate::iso9660`]):
//!
//! - BIOS with `isolinux/isolinux.cfg`: isolinux, whose Tab edits the
//!   default entry's command line.
//! - Otherwise GRUB (`boot/grub/grub.cfg`): the default entry
//!   (`set default=N` in `grub.cfg` or a file it `source`s, else 0; only
//!   top-level `menuentry` blocks of `grub.cfg` count) and the line of its
//!   `linux` command.

use std::path::Path;

use avm_domain::{Firmware, KernelEdit};

/// How to edit the kernel line of the ISO's default boot entry under
/// `firmware`, or why it cannot be done, in words for people.
pub fn kernel_edit(iso: &Path, firmware: Firmware) -> Result<KernelEdit, String> {
    let read = |path: &str| -> Result<Option<String>, String> {
        crate::iso9660::read_file(iso, path)
            .map(|b| b.map(|b| String::from_utf8_lossy(&b).into_owned()))
            .map_err(|e| format!("cannot read {path} from the ISO: {e}"))
    };
    if firmware == Firmware::Bios
        && let Some(cfg) = read("isolinux/isolinux.cfg")?
    {
        return isolinux(&cfg, &read);
    }
    let Some(grub) = read("boot/grub/grub.cfg")? else {
        return Err("the ISO has neither isolinux nor GRUB (boot/grub/grub.cfg)".into());
    };
    // Under BIOS, GRUB boots only from its own El Torito image; an ISO
    // without it boots something else there (syslinux from another path).
    if firmware == Firmware::Bios && read("boot/grub/i386-pc/eltorito.img")?.is_none() {
        return Err(
            "under BIOS this ISO boots neither isolinux (isolinux/isolinux.cfg) nor \
                    GRUB (boot/grub/i386-pc/eltorito.img); choose UEFI"
                .into(),
        );
    }
    let default = grub_default(&grub, &read, 0)?.unwrap_or(0);
    let items = grub_items(&grub, &read, 0)?;
    let body = items
        .get(default as usize)
        .ok_or_else(|| format!("GRUB's default entry {default} does not exist"))?
        .as_ref()
        .ok_or_else(|| format!("GRUB's default entry {default} is a submenu"))?;
    body.iter()
        .position(|line| matches!(line.split_whitespace().next(), Some("linux" | "linuxefi")))
        .map(|line| KernelEdit::Grub {
            line: line as u32 + GRUB_EDITOR_LINES_ABOVE_BODY,
        })
        .ok_or_else(|| format!("GRUB's default entry {default} has no linux line"))
}

/// GRUB's editor shows two lines above an entry's body: the
/// `setparams '<title>'` GRUB puts in front of every `menuentry`, and the
/// rest of the line that opens the block (empty when `{` ends it).
const GRUB_EDITOR_LINES_ABOVE_BODY: u32 = 2;

type Reader<'a> = dyn Fn(&str) -> Result<Option<String>, String> + 'a;

/// How deep `source` and `include` are followed.
const MAX_NESTING: u32 = 8;

/// The first `set default=N` in `cfg` or the files it sources.
fn grub_default(cfg: &str, read: &Reader, depth: u32) -> Result<Option<u32>, String> {
    for line in cfg.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("set default=") {
            let value = value.trim().trim_matches(['"', '\'']);
            return value.parse().map(Some).map_err(|_| {
                format!(
                    "GRUB's default entry is \"{value}\": A-VM needs a number to find \
                     the entry to edit"
                )
            });
        }
        let mut words = line.split_whitespace();
        if words.next() == Some("source")
            && depth < MAX_NESTING
            && let Some(path) = words.next().and_then(|p| p.strip_prefix('/'))
            && let Some(sourced) = read(path)?
            && let Some(d) = grub_default(&sourced, read, depth + 1)?
        {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

/// GRUB's top-level menu items in order, as `default=N` counts them: a
/// `menuentry` gives its body's lines, a `submenu` `None`. Files that are
/// `source`d at the top level add their items where they are sourced.
fn grub_items(cfg: &str, read: &Reader, depth: u32) -> Result<Vec<Option<Vec<String>>>, String> {
    let mut items = Vec::new();
    let mut level = 0i32;
    // The item being read: `Some(body)` for a menuentry, `None` for a submenu.
    let mut current: Option<Option<Vec<String>>> = None;
    for line in cfg.lines() {
        let trimmed = line.trim();
        let (opens, closes) = if trimmed.starts_with('#') {
            (0, 0)
        } else {
            (
                trimmed.matches('{').count() as i32,
                trimmed.matches('}').count() as i32,
            )
        };
        if level == 0 && current.is_none() {
            let entry = trimmed.starts_with("menuentry ");
            if entry || trimmed.starts_with("submenu ") {
                if opens > closes {
                    current = Some(entry.then(Vec::new));
                    level = opens - closes;
                } else {
                    // A block on one line.
                    items.push(entry.then(Vec::new));
                }
                continue;
            }
            let mut words = trimmed.split_whitespace();
            if words.next() == Some("source")
                && depth < MAX_NESTING
                && let Some(path) = words.next().and_then(|p| p.strip_prefix('/'))
                && let Some(sourced) = read(path)?
            {
                items.extend(grub_items(&sourced, read, depth + 1)?);
            }
            continue;
        }
        let before = level;
        level += opens - closes;
        if let Some(item) = current.as_mut() {
            if level <= 0 {
                items.push(current.take().unwrap_or_default());
                level = 0;
            } else if before >= 1
                && let Some(body) = item.as_mut()
            {
                body.push(line.to_owned());
            }
        }
        level = level.max(0);
    }
    Ok(items)
}

/// isolinux: its default entry must be a kernel entry, which Tab edits.
fn isolinux(cfg: &str, read: &Reader) -> Result<KernelEdit, String> {
    let mut lines = Vec::new();
    collect_isolinux(cfg, read, 0, &mut lines)?;
    let mut labels: Vec<(String, bool, bool)> = Vec::new(); // name, default, kernel
    let mut default_name = None;
    for line in &lines {
        let mut words = line.split_whitespace();
        match (
            words.next().map(str::to_ascii_lowercase).as_deref(),
            words.next(),
        ) {
            (Some("label"), Some(name)) => labels.push((name.to_owned(), false, false)),
            (Some("menu"), Some(w)) if w.eq_ignore_ascii_case("default") => {
                if let Some(l) = labels.last_mut() {
                    l.1 = true;
                }
            }
            (Some("linux" | "kernel"), Some(_)) => {
                if let Some(l) = labels.last_mut() {
                    l.2 = true;
                }
            }
            (Some("default"), Some(name)) if !name.ends_with(".c32") => {
                default_name = Some(name.to_owned());
            }
            _ => {}
        }
    }
    let default = labels
        .iter()
        .find(|l| l.1)
        .or_else(|| default_name.and_then(|n| labels.iter().find(|l| l.0 == n)));
    match default {
        Some((_, _, false)) => {
            Err("isolinux's default entry is not an editable kernel entry".into())
        }
        _ => Ok(KernelEdit::Isolinux),
    }
}

fn collect_isolinux(
    cfg: &str,
    read: &Reader,
    depth: u32,
    out: &mut Vec<String>,
) -> Result<(), String> {
    for line in cfg.lines() {
        let mut words = line.split_whitespace();
        if words
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("include"))
            && depth < MAX_NESTING
            && let Some(file) = words.next()
        {
            let path = match file.strip_prefix('/') {
                Some(abs) => abs.to_owned(),
                None => format!("isolinux/{file}"),
            };
            if let Some(included) = read(&path)? {
                collect_isolinux(&included, read, depth + 1, out)?;
            }
            continue;
        }
        out.push(line.trim().to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iso9660::testiso;

    // The configuration of debian-live-13.8.0-amd64-standard.iso, as read
    // on 2026-12-21.
    const DEBIAN_GRUB: &str = r#"source /boot/grub/config.cfg

# Live boot
menuentry "Live system (amd64)" --hotkey=l {
	linux	/live/vmlinuz-6.12.117+deb13-amd64 boot=live components quiet splash findiso=${iso_path}
	initrd	/live/initrd.img-6.12.117+deb13-amd64
}
menuentry "Live system (amd64 fail-safe mode)" {
	linux	/live/vmlinuz-6.12.117+deb13-amd64 boot=live components memtest noapic noapm nodma nomce nosmp nosplash vga=788
	initrd	/live/initrd.img-6.12.117+deb13-amd64
}

# You can add more entries like this
# menuentry "Alternate live boot" {
# linux /live/vmlinuz-6.12.117+deb13-amd64 boot=live components quiet splash findiso=${iso_path} custom options here
# initrd /live/initrd.img-6.12.117+deb13-amd64
# }

# Installer (if any)
if true; then

source	/boot/grub/install_start.cfg

submenu 'Advanced install options ...' --hotkey=a {

	source /boot/grub/theme.cfg

	source	/boot/grub/install.cfg

}
fi

submenu 'Utilities...' --hotkey=u {

	source /boot/grub/theme.cfg

	# Verify the checksums
	if true; then
		menuentry "Verify integrity of the boot medium" --hotkey=v {
			linux	/live/vmlinuz-6.12.117+deb13-amd64 boot=live components   findiso=${iso_path} verify-checksums
			initrd	/live/initrd.img-6.12.117+deb13-amd64
		}
	fi
}
"#;
    const DEBIAN_GRUB_CONFIG: &str = "set default=0\n\nif [ x$feature_default_font_path = xy ] ; then\n    font=unicode\nelse\n    font=$prefix/unicode.pf2\nfi\n\ninsmod gfxterm\ninsmod png\n\nsource /boot/grub/theme.cfg\n\nterminal_output gfxterm\n";
    const DEBIAN_ISOLINUX: &str = "include menu.cfg\ndefault vesamenu.c32\nprompt 0\ntimeout 0\n";
    const DEBIAN_MENU: &str = "menu hshift 0\nmenu width 82\n\nmenu title Boot menu\ninclude stdmenu.cfg\ninclude live.cfg\ninclude install.cfg\nmenu begin utilities\n\tmenu label ^Utilities\n\tmenu title Utilities\n\tinclude stdmenu.cfg\n\tlabel mainmenu\n\t\tmenu label ^Back..\n\t\tmenu exit\n\tinclude utilities.cfg\nmenu end\n\nmenu clear\n";
    const DEBIAN_LIVE: &str = "label live-amd64\n\tmenu label ^Live system (amd64)\n\tmenu default\n\tlinux /live/vmlinuz\n\tinitrd /live/initrd.img\n\tappend boot=live components quiet splash\n\nlabel live-amd64-failsafe\n\tmenu label Live system (amd64 fail-safe mode)\n\tlinux /live/vmlinuz\n\tinitrd /live/initrd.img\n\tappend boot=live components memtest noapic noapm nodma nomce nosmp nosplash vga=788\n";

    fn iso(tag: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("avm-bootloader-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t.iso");
        std::fs::write(&p, testiso::build(files, true)).unwrap();
        p
    }

    fn done(p: &Path) {
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn debian_live_layouts() {
        let p = iso(
            "deb",
            &[
                ("boot/grub/grub.cfg", DEBIAN_GRUB.as_bytes()),
                ("boot/grub/config.cfg", DEBIAN_GRUB_CONFIG.as_bytes()),
                ("isolinux/isolinux.cfg", DEBIAN_ISOLINUX.as_bytes()),
                ("isolinux/menu.cfg", DEBIAN_MENU.as_bytes()),
                ("isolinux/live.cfg", DEBIAN_LIVE.as_bytes()),
            ],
        );
        assert_eq!(kernel_edit(&p, Firmware::Bios), Ok(KernelEdit::Isolinux));
        // GRUB's editor shows `setparams 'Live system (amd64)'` and the
        // rest of the `{` line above the body (seen on the real ISO).
        assert_eq!(
            kernel_edit(&p, Firmware::Uefi),
            Ok(KernelEdit::Grub { line: 2 })
        );
        done(&p);
    }

    #[test]
    fn grub_entry_and_line_are_found() {
        let grub = "set default=1\nsubmenu 'Tools' {\n  menuentry 'inner' {\n    linux /x\n  }\n}\nmenuentry 'first' {\n  linux /a\n}\nmenuentry 'second' {\n  insmod gzio\n  set x=y\n  linux /k quiet\n  initrd /i\n}\n";
        let p = iso("grub", &[("boot/grub/grub.cfg", grub.as_bytes())]);
        // The submenu is item 0, so default=1 is 'first'.
        assert_eq!(
            kernel_edit(&p, Firmware::Uefi),
            Ok(KernelEdit::Grub { line: 2 })
        );
        done(&p);
        let p = iso(
            "grub2",
            &[(
                "boot/grub/grub.cfg",
                grub.replace("default=1", "default=2").as_bytes(),
            )],
        );
        assert_eq!(
            kernel_edit(&p, Firmware::Uefi),
            Ok(KernelEdit::Grub { line: 4 })
        );
        done(&p);
    }

    #[test]
    fn entries_in_sourced_files_count_in_order() {
        let main =
            "set default=DEFAULT\nsource /boot/grub/extra.cfg\nmenuentry 'main' {\n  linux /k\n}\n";
        let extra = "menuentry 'extra' {\n  insmod gzio\n  linux /x\n}\n";
        for (default, line) in [("0", 3), ("1", 2)] {
            let p = iso(
                &format!("src{default}"),
                &[
                    (
                        "boot/grub/grub.cfg",
                        main.replace("DEFAULT", default).as_bytes(),
                    ),
                    ("boot/grub/extra.cfg", extra.as_bytes()),
                ],
            );
            assert_eq!(
                kernel_edit(&p, Firmware::Uefi),
                Ok(KernelEdit::Grub { line }),
                "default {default}"
            );
            done(&p);
        }
    }

    #[test]
    fn a_default_that_is_not_a_number_is_refused() {
        let grub = "set default=\"${saved_entry}\"\nmenuentry 'a' {\n  linux /k\n}\n";
        let p = iso("named", &[("boot/grub/grub.cfg", grub.as_bytes())]);
        let err = kernel_edit(&p, Firmware::Uefi).unwrap_err();
        assert!(
            err.contains("${saved_entry}") && err.contains("number"),
            "{err}"
        );
        done(&p);
    }

    #[test]
    fn a_default_entry_without_a_kernel_is_explained() {
        let grub = "menuentry 'firmware' {\n  fwsetup\n}\n";
        let p = iso("nolinux", &[("boot/grub/grub.cfg", grub.as_bytes())]);
        assert_eq!(
            kernel_edit(&p, Firmware::Uefi),
            Err("GRUB's default entry 0 has no linux line".to_owned())
        );
        done(&p);
        let p = iso(
            "noiso",
            &[
                ("isolinux/isolinux.cfg", b"default menu\n".as_slice()),
                (
                    "isolinux/live.cfg",
                    b"label x\n  menu default\n  com32 hdt.c32\n".as_slice(),
                ),
                ("isolinux/x.cfg", b"".as_slice()),
            ],
        );
        let with_include = iso(
            "inc",
            &[
                ("isolinux/isolinux.cfg", b"include live.cfg\n".as_slice()),
                (
                    "isolinux/live.cfg",
                    b"label x\n  menu default\n  com32 hdt.c32\n".as_slice(),
                ),
            ],
        );
        assert_eq!(
            kernel_edit(&with_include, Firmware::Bios),
            Err("isolinux's default entry is not an editable kernel entry".to_owned())
        );
        done(&p);
        done(&with_include);
    }

    #[test]
    #[ignore = "needs AVM_TEST_LIVE_ISO (a Debian live ISO)"]
    fn the_real_debian_live_iso() {
        let Some(path) = std::env::var_os("AVM_TEST_LIVE_ISO") else {
            return;
        };
        let p = Path::new(&path);
        assert_eq!(kernel_edit(p, Firmware::Bios), Ok(KernelEdit::Isolinux));
        assert_eq!(
            kernel_edit(p, Firmware::Uefi),
            Ok(KernelEdit::Grub { line: 2 })
        );
    }

    #[test]
    fn missing_loaders_are_explained() {
        let p = iso("none", &[("live/readme.txt", b"hi".as_slice())]);
        assert_eq!(
            kernel_edit(&p, Firmware::Uefi),
            Err("the ISO has neither isolinux nor GRUB (boot/grub/grub.cfg)".to_owned())
        );
        done(&p);
    }

    /// Under BIOS, GRUB's config alone does not say GRUB boots: Arch, for
    /// one, boots syslinux from boot/syslinux and keeps GRUB for UEFI.
    #[test]
    fn bios_edits_grub_only_when_grub_boots_under_bios() {
        let grub = "menuentry 'a' {\n  linux /k\n}\n";
        let p = iso(
            "nobios",
            &[
                ("boot/grub/grub.cfg", grub.as_bytes()),
                ("boot/syslinux/syslinux.cfg", b"default a\n".as_slice()),
            ],
        );
        let err = kernel_edit(&p, Firmware::Bios).unwrap_err();
        assert!(err.contains("BIOS") && err.contains("UEFI"), "{err}");
        assert_eq!(
            kernel_edit(&p, Firmware::Uefi),
            Ok(KernelEdit::Grub { line: 2 })
        );
        done(&p);
        let p = iso(
            "grubbios",
            &[
                ("boot/grub/grub.cfg", grub.as_bytes()),
                ("boot/grub/i386-pc/eltorito.img", b"img".as_slice()),
            ],
        );
        assert_eq!(
            kernel_edit(&p, Firmware::Bios),
            Ok(KernelEdit::Grub { line: 2 })
        );
        done(&p);
    }
}
