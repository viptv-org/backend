use crate::{Error, capabilities::*, profile::*};

/// Plugins whose catalogs join Discovery next to the browsing plugin but never replace it.
pub const PROVIDER_CATALOG_PLUGINS: &[&str] = &["xtream"];

#[derive(Default)]
pub struct Registry {
    plugins: Vec<PluginDescriptor>,
}

impl Registry {
    pub fn builtin() -> Self {
        Self {
            plugins: builtins(),
        }
    }
    pub fn plugins(&self, mode: ExecutionMode) -> Vec<&PluginDescriptor> {
        self.plugins
            .iter()
            .filter(|p| p.locations.contains(&mode))
            .collect()
    }
    pub fn validate(
        &self,
        profile: &ProfileConfiguration,
        connections: &[IntegrationConnection],
    ) -> Result<(), Error> {
        let browsing_plugin = profile.browsing_plugin();
        let browser = self
            .plugins
            .iter()
            .find(|p| p.id == browsing_plugin)
            .ok_or(Error::Unavailable)?;
        if !browser.locations.contains(&profile.mode)
            || !browser.capabilities.contains(&Capability::Discovery)
            || PROVIDER_CATALOG_PLUGINS.contains(&browsing_plugin)
        {
            return Err(Error::Unavailable);
        }
        let mut seen = std::collections::HashSet::new();
        for assignment in &profile.assignments {
            if !seen.insert(&assignment.connection_id) {
                return Err(Error::Conflict);
            }
            let connection = connections
                .iter()
                .find(|c| c.id == assignment.connection_id)
                .ok_or(Error::Forbidden)?;
            if connection.account_id != profile.scope.account_id
                || connection
                    .private_profile_id
                    .as_ref()
                    .is_some_and(|p| p != &profile.scope.profile_id)
            {
                return Err(Error::Forbidden);
            }
            let plugin = self
                .plugins
                .iter()
                .find(|p| p.id == connection.plugin_id)
                .ok_or(Error::Unavailable)?;
            if !plugin.locations.contains(&profile.mode) {
                return Err(Error::Unavailable);
            }
            if assignment.enabled.iter().any(|cap| {
                !plugin.capabilities.contains(cap) || !connection.capabilities.contains(cap)
            }) {
                return Err(Error::Unavailable);
            }
        }
        Ok(())
    }
    pub fn connections_for<'a>(
        &self,
        profile: &ProfileConfiguration,
        connections: &'a [IntegrationConnection],
        capability: Capability,
    ) -> Result<Vec<&'a IntegrationConnection>, Error> {
        self.validate(profile, connections)?;
        let browsing_plugin = profile.browsing_plugin();
        Ok(connections
            .iter()
            .filter(|c| {
                c.enabled
                    && profile
                        .assignments
                        .iter()
                        .any(|a| a.connection_id == c.id && a.enabled.contains(&capability))
                    && match capability {
                        Capability::Metadata => c.plugin_id == browsing_plugin,
                        Capability::Discovery => {
                            c.plugin_id == browsing_plugin
                                || PROVIDER_CATALOG_PLUGINS.contains(&c.plugin_id.as_str())
                        }
                        _ => true,
                    }
            })
            .collect())
    }
}
