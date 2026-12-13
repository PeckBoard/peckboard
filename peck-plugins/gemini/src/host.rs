//! FFI layer for Peckboard core host functions.

pub enum HostFn {
    EmitProviderEvent,
    ProviderShouldStop,
    ProviderGetMcpConfig,
    ProviderWriteFile,
    ProviderReadFile,
    ProviderSpawn,
    ProviderReadLine,
    ProviderKill,
    ProviderProbe,
    GetPluginSetting,
    StorePut,
    StoreGet,
}

impl HostFn {
    pub fn name(self) -> &'static str {
        match self {
            HostFn::EmitProviderEvent => "peckboard_emit_provider_event",
            HostFn::ProviderShouldStop => "peckboard_provider_should_stop",
            HostFn::ProviderGetMcpConfig => "peckboard_provider_get_mcp_config",
            HostFn::ProviderWriteFile => "peckboard_provider_write_file",
            HostFn::ProviderReadFile => "peckboard_provider_read_file",
            HostFn::ProviderSpawn => "peckboard_provider_spawn",
            HostFn::ProviderReadLine => "peckboard_provider_read_line",
            HostFn::ProviderKill => "peckboard_provider_kill",
            HostFn::ProviderProbe => "peckboard_provider_probe",
            HostFn::GetPluginSetting => "peckboard_get_plugin_setting",
            HostFn::StorePut => "peckboard_store_put",
            HostFn::StoreGet => "peckboard_store_get",
        }
    }
}

pub fn call_host(which: HostFn, input: &serde_json::Value) -> Result<serde_json::Value, String> {
    peck_plugin_native_host::call_json(which.name(), input)
}
