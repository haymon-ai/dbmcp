//! Install channel reported as the `dbmcp.install.channel` resource attribute.

/// How this dbmcp binary was installed, read from `DBMCP_INSTALL_CHANNEL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Launched by the Claude Code or Codex plugin.
    Plugin,
    /// Launched by the npm launcher.
    Npm,
    /// Running in the published Docker image.
    Docker,
    /// Deployed by the Helm chart.
    Helm,
    /// `DBMCP_INSTALL_CHANNEL` unset or empty.
    Direct,
    /// `DBMCP_INSTALL_CHANNEL` set to an unlisted value.
    Unknown,
}

impl Channel {
    /// Returns the resource attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Npm => "npm",
            Self::Docker => "docker",
            Self::Helm => "helm",
            Self::Direct => "direct",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_spells_each_attribute_value() {
        assert_eq!(Channel::Plugin.as_str(), "plugin");
        assert_eq!(Channel::Npm.as_str(), "npm");
        assert_eq!(Channel::Docker.as_str(), "docker");
        assert_eq!(Channel::Helm.as_str(), "helm");
        assert_eq!(Channel::Direct.as_str(), "direct");
        assert_eq!(Channel::Unknown.as_str(), "unknown");
    }

    #[test]
    fn channel_display_matches_attribute_value() {
        for channel in [
            Channel::Plugin,
            Channel::Npm,
            Channel::Docker,
            Channel::Helm,
            Channel::Direct,
            Channel::Unknown,
        ] {
            assert_eq!(channel.to_string(), channel.as_str());
        }
    }
}
