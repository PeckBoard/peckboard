//! FFI layer: Peckboard core host functions this plugin calls. Same envelope
//! contract as the other Rust plugins: JSON-string-in / JSON-string-out, an
//! `{"error": ...}` reply surfaced as `Err(String)`.

#[allow(dead_code)]
pub enum HostFn {
    RegisterProvider,
    EmitProviderEvent,
    ProviderShouldStop,
    ProviderReadStdin,
    ProviderTakeMessage,
    ProviderGetSession,
    ProviderGetMcpConfig,
    ProviderInvokeMcp,
    ProviderSpawn,
    ProviderReadLine,
    GetPluginSetting,
    HttpRequest,
    StorePut,
    StoreGet,
    StoreList,
    StoreDelete,
}
impl HostFn {
    pub fn name(self) -> &'static str {
        match self {
            HostFn::RegisterProvider => "peckboard_register_provider",
            HostFn::EmitProviderEvent => "peckboard_emit_provider_event",
            HostFn::ProviderShouldStop => "peckboard_provider_should_stop",
            HostFn::ProviderReadStdin => "peckboard_provider_read_stdin",
            HostFn::ProviderTakeMessage => "peckboard_provider_take_message",
            HostFn::ProviderGetSession => "peckboard_provider_get_session",
            HostFn::ProviderGetMcpConfig => "peckboard_provider_get_mcp_config",
            HostFn::ProviderInvokeMcp => "peckboard_provider_invoke_mcp",
            HostFn::ProviderSpawn => "peckboard_provider_spawn",
            HostFn::ProviderReadLine => "peckboard_provider_read_line",
            HostFn::GetPluginSetting => "peckboard_get_plugin_setting",
            HostFn::HttpRequest => "peckboard_http_request",
            HostFn::StorePut => "peckboard_store_put",
            HostFn::StoreGet => "peckboard_store_get",
            HostFn::StoreList => "peckboard_store_list",
            HostFn::StoreDelete => "peckboard_store_delete",
        }
    }
}

pub fn call_host(which: HostFn, input: &serde_json::Value) -> Result<serde_json::Value, String> {
    peck_plugin_native_host::call_json(which.name(), input)
}
