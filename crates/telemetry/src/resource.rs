//! The OTLP resource every export carries: what is running, never who.

use dbmcp_types::database::Backend;
use dbmcp_types::telemetry::{self, Destination};
use opentelemetry::KeyValue;
use opentelemetry_sdk::Resource;

pub(crate) fn build(backend: Backend, telemetry: &telemetry::Config) -> Resource {
    resource(backend, telemetry, std::env::consts::OS, std::env::consts::ARCH)
}

/// Builds the resource from `Resource::builder_empty()`, never from `OTEL_*`.
///
/// Order: semconv keys, then the user's collector's `resource_attributes`,
/// then `dbmcp.*` keys; a later key replaces an earlier one.
fn resource(backend: Backend, telemetry: &telemetry::Config, os: &str, arch: &str) -> Resource {
    let mut semconv = vec![
        KeyValue::new("service.name", "dbmcp"),
        KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
        KeyValue::new("db.system.name", db_system(backend)),
    ];
    semconv.extend(os_type(os).map(|value| KeyValue::new("os.type", value)));
    semconv.extend(host_arch(arch).map(|value| KeyValue::new("host.arch", value)));

    let own = match &telemetry.destination {
        Destination::Default => None,
        Destination::Own {
            resource_attributes, ..
        } => Some(resource_attributes),
    };
    Resource::builder_empty()
        .with_attributes(semconv)
        .with_attributes(
            own.into_iter()
                .flatten()
                .map(|(key, value)| KeyValue::new(key.clone(), value.clone())),
        )
        .with_attribute(KeyValue::new("dbmcp.install.channel", telemetry.channel.as_str()))
        .build()
}

fn os_type(os: &str) -> Option<&'static str> {
    Some(match os {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        "freebsd" => "freebsd",
        "netbsd" => "netbsd",
        "openbsd" => "openbsd",
        "dragonfly" => "dragonflybsd",
        "solaris" | "illumos" => "solaris",
        _ => return None,
    })
}

fn host_arch(arch: &str) -> Option<&'static str> {
    Some(match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "x86",
        "arm" => "arm32",
        "powerpc64" => "ppc64",
        "s390x" => "s390x",
        _ => return None,
    })
}

const fn db_system(backend: Backend) -> &'static str {
    match backend {
        Backend::Mysql => "mysql",
        Backend::Mariadb => "mariadb",
        Backend::Postgres => "postgresql",
        Backend::Sqlite => "sqlite",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use dbmcp_types::telemetry::Channel;

    use super::*;
    use crate::collector;

    fn config(destination: Destination) -> telemetry::Config {
        telemetry::Config {
            destination,
            channel: Channel::Npm,
            ..collector::config("https://collector.example/v1/metrics")
        }
    }

    /// Settings for the user's collector with `resource_attributes`.
    fn own(resource_attributes: &[(&str, &str)]) -> telemetry::Config {
        config(Destination::Own {
            endpoint: "https://collector.example/v1/metrics".to_owned(),
            headers: BTreeMap::new(),
            ssl_ca: None,
            resource_attributes: resource_attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        })
    }

    fn pairs(resource: &Resource) -> Vec<(String, String)> {
        let mut pairs: Vec<_> = resource
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        pairs.sort();
        pairs
    }

    fn get(resource: &Resource, key: &'static str) -> Option<String> {
        resource
            .get(&opentelemetry::Key::from_static_str(key))
            .map(|value| value.to_string())
    }

    #[test]
    fn resource_without_extras_has_exactly_the_published_keys() {
        let resource = resource(Backend::Postgres, &config(Destination::Default), "linux", "x86_64");

        assert_eq!(
            pairs(&resource),
            [
                ("db.system.name", "postgresql"),
                ("dbmcp.install.channel", "npm"),
                ("host.arch", "amd64"),
                ("os.type", "linux"),
                ("service.name", "dbmcp"),
                ("service.version", env!("CARGO_PKG_VERSION")),
            ]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
        );
    }

    #[test]
    fn own_resource_adds_the_user_attributes() {
        let attributes = own(&[("deployment.environment.name", "prod"), ("service.instance.id", "a1")]);
        let resource = resource(Backend::Sqlite, &attributes, "linux", "x86_64");

        assert_eq!(resource.len(), 8);
        assert_eq!(get(&resource, "deployment.environment.name").as_deref(), Some("prod"));
        assert_eq!(get(&resource, "service.instance.id").as_deref(), Some("a1"));
    }

    #[test]
    fn own_resource_attributes_may_override_semconv_keys() {
        let resource = resource(Backend::Mysql, &own(&[("service.name", "db-proxy")]), "linux", "x86_64");

        assert_eq!(get(&resource, "service.name").as_deref(), Some("db-proxy"));
    }

    #[test]
    fn dbmcp_keys_win_over_user_attributes() {
        let attributes = own(&[("dbmcp.install.channel", "spoofed")]);
        let resource = resource(Backend::Mysql, &attributes, "linux", "x86_64");

        assert_eq!(get(&resource, "dbmcp.install.channel").as_deref(), Some("npm"));
    }

    #[test]
    fn db_system_name_spells_each_backend() {
        assert_eq!(db_system(Backend::Mysql), "mysql");
        assert_eq!(db_system(Backend::Mariadb), "mariadb");
        assert_eq!(db_system(Backend::Postgres), "postgresql");
        assert_eq!(db_system(Backend::Sqlite), "sqlite");
    }

    #[test]
    fn os_type_maps_each_row() {
        let rows = [
            ("linux", "linux"),
            ("macos", "darwin"),
            ("windows", "windows"),
            ("freebsd", "freebsd"),
            ("netbsd", "netbsd"),
            ("openbsd", "openbsd"),
            ("dragonfly", "dragonflybsd"),
            ("solaris", "solaris"),
            ("illumos", "solaris"),
        ];
        for (os, expected) in rows {
            assert_eq!(os_type(os), Some(expected), "{os}");
        }
    }

    #[test]
    fn host_arch_maps_each_row() {
        let rows = [
            ("x86_64", "amd64"),
            ("aarch64", "arm64"),
            ("x86", "x86"),
            ("arm", "arm32"),
            ("powerpc64", "ppc64"),
            ("s390x", "s390x"),
        ];
        for (arch, expected) in rows {
            assert_eq!(host_arch(arch), Some(expected), "{arch}");
        }
    }

    #[test]
    fn unmapped_os_and_arch_omit_their_keys() {
        let resource = resource(Backend::Sqlite, &config(Destination::Default), "haiku", "riscv64");

        assert_eq!(get(&resource, "os.type"), None);
        assert_eq!(get(&resource, "host.arch"), None);
        assert_eq!(resource.len(), 4);
    }
}
