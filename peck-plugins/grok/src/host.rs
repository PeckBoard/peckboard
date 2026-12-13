//! FFI layer: Peckboard core host functions this plugin calls.

pub enum HostFn {
    RegisterProvider,
    EmitProviderEvent,
    ProviderShouldStop,
    ProviderTakeMessage,
    ProviderGetSession,
    ProviderGetMcpConfig,
    ProviderAccountEnv,
    ProviderWriteFile,
    ProviderReadFile,
    ProviderSpawn,
    ProviderReadLine,
    ProviderWriteStdin,
    ProviderReadStdin,
    ProviderKill,
    ProviderProbe,
    ProviderListAccounts,
    ProviderInvokeMcp,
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
            HostFn::ProviderTakeMessage => "peckboard_provider_take_message",
            HostFn::ProviderGetSession => "peckboard_provider_get_session",
            HostFn::ProviderGetMcpConfig => "peckboard_provider_get_mcp_config",
            HostFn::ProviderAccountEnv => "peckboard_provider_account_env",
            HostFn::ProviderWriteFile => "peckboard_provider_write_file",
            HostFn::ProviderReadFile => "peckboard_provider_read_file",
            HostFn::ProviderSpawn => "peckboard_provider_spawn",
            HostFn::ProviderReadLine => "peckboard_provider_read_line",
            HostFn::ProviderWriteStdin => "peckboard_provider_write_stdin",
            HostFn::ProviderReadStdin => "peckboard_provider_read_stdin",
            HostFn::ProviderKill => "peckboard_provider_kill",
            HostFn::ProviderProbe => "peckboard_provider_probe",
            HostFn::ProviderListAccounts => "peckboard_provider_list_accounts",
            HostFn::ProviderInvokeMcp => "peckboard_provider_invoke_mcp",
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
