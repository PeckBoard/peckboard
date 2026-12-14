pub mod api;
pub mod audit;
pub mod builtin;
pub mod crates;
pub mod hooks;
pub(crate) mod http_response;
pub mod manager;
pub mod notify;
pub(crate) mod permissions;
pub(crate) mod provider_packages;
pub(crate) mod provider_releases;
pub mod registry;
pub mod session_control_auth;
pub mod settings;
pub mod ssh;
pub(crate) mod update_rule;

// Untrusted plugins are WebAssembly components (`peckboard:plugin` world)
// run by `peckboard-plugin-runtime`, installed under
// `<dataDir>/plugins/components/`. Trusted first-party providers are crates
// compiled into the binary (`crates` / `BuiltinPluginRegistry`);
// session-control is an embedded component with a built-in grant.
