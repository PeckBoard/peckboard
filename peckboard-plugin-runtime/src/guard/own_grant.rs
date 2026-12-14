//! `scope#granted-network`: the calling plugin's own effective network
//! grant. Needs no capability and reveals nothing beyond the caller's grant
//! and the current values of its own granted origin settings, which the
//! guard reads for `http-request` anyway. A plugin uses it to bind
//! programs with network access (`curl`), which the guard does not see, to
//! the same targets as brokered HTTP.

use peckboard_plugin_manifest::{Capability, Grant, HostPattern, Manifest, Origin};
use serde_json::json;

use crate::host_api::HostApi;

/// The reply of `granted-network` (JSON): `{http, hosts, origins, loopback,
/// lan, exec_network, network_programs, all_programs_network}`.
///
/// `origins` holds, in grant order and without duplicates, the current
/// value of every granted `origin_settings` setting and every entry of
/// every granted `origin_list_settings` setting that parses as an
/// http(s) origin (the same rule `http-request` applies), as
/// `scheme://host:port`. A setting the operator left out of the grant
/// contributes nothing, whatever it holds.
pub(crate) async fn granted_network(
    plugin_id: &str,
    manifest: &Manifest,
    grant: &Grant,
    api: &dyn HostApi,
) -> String {
    let net = &grant.network;
    let hosts: Vec<String> = net
        .hosts
        .iter()
        .filter_map(|h| HostPattern::parse(h).ok())
        .map(|p| p.to_string())
        .collect();

    let mut values = Vec::new();
    for key in &net.origin_settings {
        if let Some(v) = api.setting_value(plugin_id, key).await {
            values.push(v);
        }
    }
    for key in &net.origin_list_settings {
        values.extend(api.setting_list(plugin_id, key).await);
    }
    let mut origins: Vec<String> = Vec::new();
    for v in values {
        if let Ok(o) = Origin::parse(v.trim(), true) {
            let s = o.to_string();
            if !origins.contains(&s) {
                origins.push(s);
            }
        }
    }

    let exec_network = grant.has(Capability::ExecNetwork);
    let can_exec = grant.has(Capability::Exec) || grant.has(Capability::ExecAny);
    let requested = &manifest.exec.network_programs;
    // As the guard decides per call (`Grant::program_network`): with `exec`,
    // the granted programs that may connect; with `exec-any` and a manifest
    // that names `exec.network_programs`, the granted subset of those.
    let mut network_programs: Vec<&String> = Vec::new();
    if exec_network {
        if grant.has(Capability::Exec) {
            network_programs.extend(
                grant
                    .exec_programs
                    .iter()
                    .filter(|p| grant.program_network(requested, p)),
            );
        }
        if grant.has(Capability::ExecAny) && !requested.is_empty() {
            for p in &grant.exec_network_programs {
                if !network_programs.contains(&p) {
                    network_programs.push(p);
                }
            }
        }
    }
    json!({
        "http": grant.has(Capability::Http),
        "hosts": hosts,
        "origins": origins,
        "loopback": net.loopback,
        "lan": net.lan,
        "exec_network": exec_network,
        "network_programs": network_programs,
        "all_programs_network": exec_network && can_exec && requested.is_empty(),
    })
    .to_string()
}
