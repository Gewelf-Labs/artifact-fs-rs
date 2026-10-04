use fuser::{Config, MountOption};

pub(super) fn configure(config: &mut Config, name: &str) {
    config
        .mount_options
        .push(MountOption::CUSTOM(format!("subtype={name}")));
}
