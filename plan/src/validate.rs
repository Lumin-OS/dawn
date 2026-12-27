// SPDX-License-Identifier: GPL-3.0-or-later

//! Plan validation. Pure functions over [`InstallPlan`] — no I/O, no disk
//! probing (the backend re-probes the real disk separately; see SPEC.md
//! pipeline step 1). Collects every problem found rather than stopping at
//! the first, so a caller can show the user the whole list at once.

use thiserror::Error;

use crate::install_plan::{CURRENT_VERSION, Disk, DiskMode, InstallPlan, PartitionRole, Source};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ValidationError {
    #[error("plan version {found} is not supported (expected {expected})")]
    UnsupportedVersion { found: u32, expected: u32 },

    #[error("locale must not be empty")]
    EmptyLocale,

    #[error("locale {0:?} is not a valid locale name")]
    InvalidLocale(String),

    #[error("keyboard layout must not be empty")]
    EmptyKeyboardLayout,

    #[error("keyboard layout {0:?} is not a valid XKB name")]
    InvalidKeyboardLayout(String),

    #[error("keyboard variant {0:?} is not a valid XKB name")]
    InvalidKeyboardVariant(String),

    #[error("network profile {0:?} is not a plain file name")]
    InvalidNetworkProfile(String),

    #[error("timezone {0:?} is not in Region/City form")]
    InvalidTimezone(String),

    #[error("hostname {0:?} is not a valid hostname label")]
    InvalidHostname(String),

    #[error("username {0:?} is not a valid Linux username")]
    InvalidUsername(String),

    #[error("full name must not be empty")]
    EmptyFullName,

    #[error("full name must not contain a colon or control characters")]
    InvalidFullName,

    #[error("password must not be empty")]
    EmptyPassword,

    #[error("password must not contain control characters")]
    InvalidPassword,

    #[error("pacstrap installs need at least one package")]
    NoPackagesForPacstrap,

    #[error("package {0:?} is not a valid package name")]
    InvalidPackage(String),

    #[error("disk device {0:?} must be a /dev/disk/by-id/ path, not a raw device node")]
    DeviceNotById(String),

    #[error("erase mode does not take a partitions list; it writes a fixed layout")]
    PartitionsInEraseMode,

    #[error("manual mode needs a partitions list")]
    MissingPartitionsInManualMode,

    #[error("manual mode needs exactly one ESP partition, found {0}")]
    ExpectedOneEsp(usize),

    #[error("manual mode needs exactly one root partition, found {0}")]
    ExpectedOneRoot(usize),

    #[error("partition mount point {0:?} is not an absolute path")]
    InvalidMountPoint(String),

    #[error("mount point {0:?} is assigned to more than one partition")]
    DuplicateMountPoint(String),

    #[error("invalid partition assignment: {0}")]
    InvalidPartition(String),

    #[error("secure_boot.enroll requires secure_boot.microsoft_keys (v1 always keeps them)")]
    SecureBootMustKeepMicrosoftKeys,
}

pub fn validate(plan: &InstallPlan) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();

    if plan.version != CURRENT_VERSION {
        errors.push(ValidationError::UnsupportedVersion {
            found: plan.version,
            expected: CURRENT_VERSION,
        });
    }

    if plan.locale.trim().is_empty() {
        errors.push(ValidationError::EmptyLocale);
    } else if !is_valid_locale(&plan.locale) {
        errors.push(ValidationError::InvalidLocale(plan.locale.clone()));
    }

    if plan.keyboard.layout.trim().is_empty() {
        errors.push(ValidationError::EmptyKeyboardLayout);
    } else if !is_valid_xkb_name(&plan.keyboard.layout) {
        errors.push(ValidationError::InvalidKeyboardLayout(
            plan.keyboard.layout.clone(),
        ));
    }

    // An empty variant is the layout's default.
    if !plan.keyboard.variant.is_empty() && !is_valid_xkb_name(&plan.keyboard.variant) {
        errors.push(ValidationError::InvalidKeyboardVariant(
            plan.keyboard.variant.clone(),
        ));
    }

    if let Some(profile) = &plan.network_profile
        && !is_valid_network_profile(profile)
    {
        errors.push(ValidationError::InvalidNetworkProfile(profile.clone()));
    }

    if !is_valid_timezone(&plan.timezone) {
        errors.push(ValidationError::InvalidTimezone(plan.timezone.clone()));
    }

    if !is_valid_hostname(&plan.hostname) {
        errors.push(ValidationError::InvalidHostname(plan.hostname.clone()));
    }

    if plan.source == Source::Pacstrap && plan.packages.is_empty() {
        errors.push(ValidationError::NoPackagesForPacstrap);
    }

    for package in &plan.packages {
        if !is_valid_package(package) {
            errors.push(ValidationError::InvalidPackage(package.clone()));
        }
    }

    validate_disk(&plan.disk, &mut errors);

    if plan.secure_boot.enroll && !plan.secure_boot.microsoft_keys {
        errors.push(ValidationError::SecureBootMustKeepMicrosoftKeys);
    }

    if plan.user.full_name.trim().is_empty() {
        errors.push(ValidationError::EmptyFullName);
    } else if !is_valid_full_name(&plan.user.full_name) {
        errors.push(ValidationError::InvalidFullName);
    }

    if !is_valid_username(&plan.user.username) {
        errors.push(ValidationError::InvalidUsername(plan.user.username.clone()));
    }

    if plan.user.password.expose().is_empty() {
        errors.push(ValidationError::EmptyPassword);
    } else if !is_valid_password(plan.user.password.expose()) {
        errors.push(ValidationError::InvalidPassword);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn validate_disk(disk: &Disk, errors: &mut Vec<ValidationError>) {
    if !stable_device(&disk.device, false) {
        errors.push(ValidationError::DeviceNotById(disk.device.clone()));
    }

    match disk.mode {
        DiskMode::Erase => {
            if disk.partitions.is_some() {
                errors.push(ValidationError::PartitionsInEraseMode);
            }
        }
        DiskMode::Manual => {
            let Some(partitions) = &disk.partitions else {
                errors.push(ValidationError::MissingPartitionsInManualMode);
                return;
            };

            let esp_count = partitions
                .iter()
                .filter(|p| p.role == PartitionRole::Esp)
                .count();
            if esp_count != 1 {
                errors.push(ValidationError::ExpectedOneEsp(esp_count));
            }

            let root_count = partitions
                .iter()
                .filter(|p| p.role == PartitionRole::Root)
                .count();
            if root_count != 1 {
                errors.push(ValidationError::ExpectedOneRoot(root_count));
            }

            let mut seen_devices = Vec::new();
            let mut seen_mount_points = Vec::new();
            for partition in partitions {
                if !stable_device(&partition.device, true)
                    || seen_devices.contains(&partition.device)
                {
                    errors.push(ValidationError::InvalidPartition(format!(
                        "{} must name a distinct stable partition",
                        partition.device
                    )));
                }
                seen_devices.push(partition.device.clone());
                let role_matches = match partition.role {
                    PartitionRole::Esp => partition.mount_point == "/boot",
                    PartitionRole::Root => partition.mount_point == "/" && partition.format,
                    PartitionRole::Other => valid_data_mount(&partition.mount_point),
                };
                if !role_matches {
                    errors.push(ValidationError::InvalidPartition(format!("{}: ESP must use /boot; root must use / and be formatted; data needs a non-system mount point", partition.device)));
                }
                if !canonical_mount(&partition.mount_point) {
                    errors.push(ValidationError::InvalidMountPoint(
                        partition.mount_point.clone(),
                    ));
                    continue;
                }
                if seen_mount_points.contains(&partition.mount_point) {
                    errors.push(ValidationError::DuplicateMountPoint(
                        partition.mount_point.clone(),
                    ));
                } else {
                    seen_mount_points.push(partition.mount_point.clone());
                }
            }
            for (i, a) in partitions.iter().enumerate() {
                for b in partitions.iter().skip(i + 1) {
                    if a.mount_point != "/"
                        && b.mount_point.starts_with(&format!("{}/", a.mount_point))
                        || b.mount_point != "/"
                            && a.mount_point.starts_with(&format!("{}/", b.mount_point))
                    {
                        errors.push(ValidationError::InvalidPartition(
                            "nested data mounts are not supported".into(),
                        ));
                    }
                }
            }
        }
    }
}

fn stable_device(path: &str, partition: bool) -> bool {
    let name = path.strip_prefix("/dev/disk/by-id/").or_else(|| {
        partition
            .then(|| path.strip_prefix("/dev/disk/by-partuuid/"))
            .flatten()
    });
    name.is_some_and(|s| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.contains('/')
            && !s.chars().any(char::is_whitespace)
    })
}

fn canonical_mount(path: &str) -> bool {
    path == "/"
        || path.starts_with('/')
            && path.split('/').skip(1).all(|s| {
                !s.is_empty()
                    && s != "."
                    && s != ".."
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
            })
}

fn valid_data_mount(path: &str) -> bool {
    canonical_mount(path)
        && ![
            "/", "/boot", "/etc", "/usr", "/var", "/dev", "/proc", "/sys", "/run", "/tmp", "/mnt",
            "/bin", "/sbin", "/lib", "/lib64",
        ]
        .iter()
        .any(|p| path == *p || *p != "/" && path.starts_with(&format!("{p}/")))
}

/// A conservative subset of `useradd`'s NAME_REGEX: starts with a lowercase
/// letter or underscore, then lowercase letters, digits, underscores or
/// hyphens, at most 32 characters.
pub fn is_valid_username(username: &str) -> bool {
    if username.is_empty() || username.len() > 32 {
        return false;
    }
    let mut chars = username.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// RFC 1123 hostname label: 1-63 characters, alphanumeric or hyphen, and it
/// doesn't start or end with a hyphen.
pub fn is_valid_hostname(hostname: &str) -> bool {
    if hostname.is_empty() || hostname.len() > 63 {
        return false;
    }
    if hostname.starts_with('-') || hostname.ends_with('-') {
        return false;
    }
    hostname
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A locale name as glibc's `SUPPORTED` spells them (`de_DE.UTF-8`,
/// `ca_ES@valencia`). It's written into `/etc/locale.conf`, so nothing
/// that could end the line or start another setting gets through.
fn is_valid_locale(locale: &str) -> bool {
    locale.starts_with(|c: char| c.is_ascii_alphabetic())
        && locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.@".contains(c))
}

/// An XKB layout or variant name: letters, digits, `_` and `-`. Step 7
/// writes both between quotes in the X11 and Hyprland configuration.
fn is_valid_xkb_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `useradd` refuses a comment with a colon or a newline, since both
/// separate fields in `/etc/passwd`. Refusing them here keeps the install
/// from failing in step 8, after the disk was erased.
fn is_valid_full_name(full_name: &str) -> bool {
    !full_name.contains(|c: char| c == ':' || c.is_control())
}

/// A package name, or `repository/name`. pacstrap takes these as
/// arguments, so one starting with a hyphen would be an option.
fn is_valid_package(package: &str) -> bool {
    package.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && package
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._+-/".contains(c))
}

/// The name of a NetworkManager keyfile, without its extension. It comes
/// from the network's name, so spaces and any script are fine, but step 7
/// puts it in a path it reads and writes as root: it must stay one path
/// component.
fn is_valid_network_profile(profile: &str) -> bool {
    !profile.is_empty() && !profile.contains(['/', '\0'])
}

/// `chpasswd` reads one `user:password` pair per line, so a line break in
/// the password would start a pair for another account.
fn is_valid_password(password: &str) -> bool {
    !password.contains(char::is_control)
}

/// A tzdata zone name with a region: `Europe/Berlin`,
/// `America/Argentina/Buenos_Aires`, `Etc/GMT+1`. Step 7 links
/// `/etc/localtime` to it, so a `.` is refused along with `..`.
fn is_valid_timezone(timezone: &str) -> bool {
    timezone.contains('/')
        && timezone.split('/').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_+-".contains(c))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_plan::{Filesystem, Keyboard, PartitionAssignment, SecureBoot, User};
    use crate::redacted::Redacted;

    fn valid_plan() -> InstallPlan {
        InstallPlan {
            version: CURRENT_VERSION,
            locale: "en_US.UTF-8".into(),
            keyboard: Keyboard {
                layout: "us".into(),
                variant: String::new(),
            },
            timezone: "Europe/Berlin".into(),
            hostname: "ada-laptop".into(),
            source: Source::Pacstrap,
            packages: vec!["luminos-base".into(), "luminos-desktop".into()],
            network_profile: None,
            disk: Disk {
                mode: DiskMode::Erase,
                device: "/dev/disk/by-id/nvme-EXAMPLE_SERIAL".into(),
                filesystem: Filesystem::Btrfs,
                partitions: None,
            },
            secure_boot: SecureBoot {
                enroll: false,
                microsoft_keys: true,
            },
            user: User {
                full_name: "Ada Lovelace".into(),
                username: "ada".into(),
                password: Redacted::new("hunter2"),
                autologin: false,
            },
        }
    }

    #[test]
    fn accepts_a_well_formed_plan() {
        assert_eq!(validate(&valid_plan()), Ok(()));
    }

    #[test]
    fn rejects_an_unsupported_version() {
        let mut plan = valid_plan();
        plan.version = 99;
        let errors = validate(&plan).unwrap_err();
        assert!(errors.contains(&ValidationError::UnsupportedVersion {
            found: 99,
            expected: CURRENT_VERSION,
        }));
    }

    #[test]
    fn rejects_a_raw_device_path() {
        let mut plan = valid_plan();
        plan.disk.device = "/dev/nvme0n1".into();
        let errors = validate(&plan).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| matches!(e, ValidationError::DeviceNotById(_)))
        );
    }

    #[test]
    fn rejects_partitions_in_erase_mode() {
        let mut plan = valid_plan();
        plan.disk.partitions = Some(vec![]);
        let errors = validate(&plan).unwrap_err();
        assert!(errors.contains(&ValidationError::PartitionsInEraseMode));
    }

    #[test]
    fn manual_mode_needs_exactly_one_esp_and_one_root() {
        let mut plan = valid_plan();
        plan.disk.mode = DiskMode::Manual;
        plan.disk.partitions = Some(vec![PartitionAssignment {
            device: "/dev/disk/by-id/nvme-EXAMPLE_SERIAL-part1".into(),
            mount_point: "/home".into(),
            format: false,
            role: PartitionRole::Other,
        }]);
        let errors = validate(&plan).unwrap_err();
        assert!(errors.contains(&ValidationError::ExpectedOneEsp(0)));
        assert!(errors.contains(&ValidationError::ExpectedOneRoot(0)));
    }

    #[test]
    fn manual_mode_accepts_one_esp_and_one_root() {
        let mut plan = valid_plan();
        plan.disk.mode = DiskMode::Manual;
        plan.disk.partitions = Some(vec![
            PartitionAssignment {
                device: "/dev/disk/by-id/nvme-EXAMPLE_SERIAL-part1".into(),
                mount_point: "/boot".into(),
                format: false,
                role: PartitionRole::Esp,
            },
            PartitionAssignment {
                device: "/dev/disk/by-id/nvme-EXAMPLE_SERIAL-part2".into(),
                mount_point: "/".into(),
                format: true,
                role: PartitionRole::Root,
            },
        ]);
        assert_eq!(validate(&plan), Ok(()));
    }

    #[test]
    fn rejects_duplicate_mount_points() {
        let mut plan = valid_plan();
        plan.disk.mode = DiskMode::Manual;
        plan.disk.partitions = Some(vec![
            PartitionAssignment {
                device: "/dev/disk/by-id/nvme-EXAMPLE_SERIAL-part1".into(),
                mount_point: "/".into(),
                format: false,
                role: PartitionRole::Esp,
            },
            PartitionAssignment {
                device: "/dev/disk/by-id/nvme-EXAMPLE_SERIAL-part2".into(),
                mount_point: "/".into(),
                format: true,
                role: PartitionRole::Root,
            },
        ]);
        let errors = validate(&plan).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| matches!(e, ValidationError::DuplicateMountPoint(m) if m == "/"))
        );
    }

    #[test]
    fn manual_rejects_unsafe_paths_roles_duplicates_and_root_reuse() {
        let mut p = valid_plan();
        p.disk.mode = DiskMode::Manual;
        let esp = PartitionAssignment {
            device: "/dev/disk/by-id/virtio-dawn-target-part1".into(),
            mount_point: "/boot".into(),
            format: false,
            role: PartitionRole::Esp,
        };
        let root = PartitionAssignment {
            device: "/dev/disk/by-id/virtio-dawn-target-part2".into(),
            mount_point: "/".into(),
            format: true,
            role: PartitionRole::Root,
        };
        for mount in [
            "/../etc",
            "/home/../../etc",
            "/boot/EFI",
            "/etc",
            "/home/",
            "//home",
            "/usr/local",
        ] {
            p.disk.partitions = Some(vec![
                esp.clone(),
                root.clone(),
                PartitionAssignment {
                    device: "/dev/disk/by-id/virtio-dawn-target-part3".into(),
                    mount_point: mount.into(),
                    format: false,
                    role: PartitionRole::Other,
                },
            ]);
            assert!(validate(&p).is_err(), "{mount}");
        }
        let mut reused = root.clone();
        reused.format = false;
        p.disk.partitions = Some(vec![esp.clone(), reused]);
        assert!(validate(&p).is_err());
        let mut duplicate = root.clone();
        duplicate.device = esp.device.clone();
        p.disk.partitions = Some(vec![esp.clone(), duplicate]);
        assert!(validate(&p).is_err());
        let mut raw = root.clone();
        raw.device = "/dev/disk/by-id/../escape".into();
        p.disk.partitions = Some(vec![esp.clone(), raw]);
        assert!(validate(&p).is_err());
        let data = PartitionAssignment {
            device: "/dev/disk/by-partuuid/example-data".into(),
            mount_point: "/home".into(),
            format: false,
            role: PartitionRole::Other,
        };
        p.disk.partitions = Some(vec![esp, root, data]);
        assert_eq!(validate(&p), Ok(()));
    }

    #[test]
    fn secure_boot_enroll_requires_microsoft_keys() {
        let mut plan = valid_plan();
        plan.secure_boot.enroll = true;
        plan.secure_boot.microsoft_keys = false;
        let errors = validate(&plan).unwrap_err();
        assert!(errors.contains(&ValidationError::SecureBootMustKeepMicrosoftKeys));
    }

    #[test]
    fn pacstrap_needs_at_least_one_package() {
        let mut plan = valid_plan();
        plan.packages.clear();
        let errors = validate(&plan).unwrap_err();
        assert!(errors.contains(&ValidationError::NoPackagesForPacstrap));
    }

    #[test]
    fn squashfs_does_not_need_packages_listed() {
        let mut plan = valid_plan();
        plan.source = Source::Squashfs;
        plan.packages.clear();
        assert_eq!(validate(&plan), Ok(()));
    }

    #[test]
    fn empty_password_is_rejected() {
        let mut plan = valid_plan();
        plan.user.password = Redacted::new("");
        let errors = validate(&plan).unwrap_err();
        assert!(errors.contains(&ValidationError::EmptyPassword));
    }

    #[test]
    fn empty_password_error_does_not_expose_the_plan_password() {
        let mut plan = valid_plan();
        plan.user.password = Redacted::new("");
        let errors = validate(&plan).unwrap_err();
        for error in &errors {
            assert!(!format!("{error}").contains("hunter2"));
        }
    }

    #[test]
    fn locale_rules() {
        for locale in ["en_US.UTF-8", "aa_ER", "ca_ES@valencia", "eo"] {
            assert!(is_valid_locale(locale), "{locale}");
        }
        for locale in ["", ".UTF-8", "../en_US", "en_US.UTF-8\nLC_ALL=C", "en US"] {
            assert!(!is_valid_locale(locale), "{locale:?}");
        }
    }

    #[test]
    fn xkb_name_rules() {
        for name in ["us", "de", "dvorak-alt-intl", "mac_nodeadkeys", "OADG109A"] {
            assert!(is_valid_xkb_name(name), "{name}");
        }
        for name in [
            "",
            "us\"",
            "us\" }) os.execute(\"id",
            "us\n",
            "../us",
            "de(neo)",
        ] {
            assert!(!is_valid_xkb_name(name), "{name:?}");
        }
    }

    #[test]
    fn network_profile_rules() {
        for profile in ["home-wifi", "Kawiarnia pod Łosiem", "home-wifi-1", "a.b"] {
            assert!(is_valid_network_profile(profile), "{profile}");
        }
        for profile in ["", "../../shadow", "/etc/passwd", "a/b", "a\0b"] {
            assert!(!is_valid_network_profile(profile), "{profile:?}");
        }
    }

    #[test]
    fn unsafe_locale_keyboard_and_profile_are_all_reported() {
        let mut plan = valid_plan();
        plan.locale = "en_US.UTF-8\nLC_ALL=C".into();
        plan.keyboard.layout = "us\"".into();
        plan.keyboard.variant = "intl\"".into();
        plan.network_profile = Some("../home-wifi".into());
        assert_eq!(
            validate(&plan),
            Err(vec![
                ValidationError::InvalidLocale(plan.locale.clone()),
                ValidationError::InvalidKeyboardLayout("us\"".into()),
                ValidationError::InvalidKeyboardVariant("intl\"".into()),
                ValidationError::InvalidNetworkProfile("../home-wifi".into()),
            ])
        );
    }

    #[test]
    fn a_keyboard_variant_and_a_network_profile_are_accepted() {
        let mut plan = valid_plan();
        plan.keyboard.layout = "de".into();
        plan.keyboard.variant = "nodeadkeys".into();
        plan.network_profile = Some("Home Wi-Fi 2".into());
        assert_eq!(validate(&plan), Ok(()));
    }

    #[test]
    fn full_name_rules() {
        for name in ["Ada Lovelace", "Łucja O'Brien-Żak", "山田太郎"] {
            assert!(is_valid_full_name(name), "{name}");
        }
        for name in ["Ada: Lovelace", "Ada\nroot", "Ada\0"] {
            assert!(!is_valid_full_name(name), "{name:?}");
        }
    }

    #[test]
    fn package_rules() {
        for package in ["luminos-base", "gtk4", "libstdc++5", "extra/linux"] {
            assert!(is_valid_package(package), "{package}");
        }
        for package in ["", "--hookdir=/tmp/hooks", "-U", "a b", "linux\n"] {
            assert!(!is_valid_package(package), "{package:?}");
        }
    }

    #[test]
    fn a_colon_in_the_full_name_and_an_option_as_a_package_are_rejected() {
        let mut plan = valid_plan();
        plan.user.full_name = "Ada: Lovelace".into();
        plan.packages.push("--hookdir=/tmp/hooks".into());
        assert_eq!(
            validate(&plan),
            Err(vec![
                ValidationError::InvalidPackage("--hookdir=/tmp/hooks".into()),
                ValidationError::InvalidFullName,
            ])
        );
    }

    #[test]
    fn timezone_rules() {
        for zone in [
            "Europe/Berlin",
            "Etc/UTC",
            "Etc/GMT+1",
            "America/Port-au-Prince",
            "America/Argentina/Buenos_Aires",
        ] {
            assert!(is_valid_timezone(zone), "{zone}");
        }
        for zone in [
            "",
            "UTC",
            "/Berlin",
            "Europe/",
            "Europe//Berlin",
            "Europe/../../../etc/shadow",
            "Europe/Berlin\n",
        ] {
            assert!(!is_valid_timezone(zone), "{zone:?}");
        }
    }

    #[test]
    fn a_line_break_in_the_password_is_rejected_without_showing_it() {
        let mut plan = valid_plan();
        plan.user.password = Redacted::new("hunter2\nroot:hunter2");
        let errors = validate(&plan).unwrap_err();
        assert_eq!(errors, vec![ValidationError::InvalidPassword]);
        assert!(!errors[0].to_string().contains("hunter2"));
        plan.user.password = Redacted::new("zażółć: gęślą jaźń");
        assert_eq!(validate(&plan), Ok(()));
    }

    #[test]
    fn hostname_rules() {
        assert!(is_valid_hostname("ada-laptop"));
        assert!(is_valid_hostname("a"));
        assert!(!is_valid_hostname(""));
        assert!(!is_valid_hostname("-leading-hyphen"));
        assert!(!is_valid_hostname("trailing-hyphen-"));
        assert!(!is_valid_hostname("has a space"));
        assert!(!is_valid_hostname(&"a".repeat(64)));
    }

    #[test]
    fn username_rules() {
        assert!(is_valid_username("ada"));
        assert!(is_valid_username("_service"));
        assert!(is_valid_username("ada-lovelace"));
        assert!(!is_valid_username(""));
        assert!(!is_valid_username("Ada"));
        assert!(!is_valid_username("1ada"));
        assert!(!is_valid_username(&"a".repeat(33)));
    }
}
