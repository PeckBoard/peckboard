//! FFI layer for Peckboard core host functions.

pub enum HostFn {
    RegisterProvider,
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
    #[cfg(not(target_arch = "wasm32"))]
    pub fn name(self) -> &'static str {
        match self {
            HostFn::RegisterProvider => "peckboard_register_provider",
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

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::HostFn;
    use extism_pdk::*;

    #[host_fn]
    extern "ExtismHost" {
        fn peckboard_register_provider(input: String) -> String;
        fn peckboard_emit_provider_event(input: String) -> String;
        fn peckboard_provider_should_stop(input: String) -> String;
        fn peckboard_provider_get_mcp_config(input: String) -> String;
        fn peckboard_provider_write_file(input: String) -> String;
        fn peckboard_provider_read_file(input: String) -> String;
        fn peckboard_provider_spawn(input: String) -> String;
        fn peckboard_provider_read_line(input: String) -> String;
        fn peckboard_provider_kill(input: String) -> String;
        fn peckboard_provider_probe(input: String) -> String;
        fn peckboard_get_plugin_setting(input: String) -> String;
        fn peckboard_store_put(input: String) -> String;
        fn peckboard_store_get(input: String) -> String;
    }

    pub fn call_host(
        which: HostFn,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let encoded = input.to_string();
        let output = unsafe {
            match which {
                HostFn::RegisterProvider => peckboard_register_provider(encoded),
                HostFn::EmitProviderEvent => peckboard_emit_provider_event(encoded),
                HostFn::ProviderShouldStop => peckboard_provider_should_stop(encoded),
                HostFn::ProviderGetMcpConfig => peckboard_provider_get_mcp_config(encoded),
                HostFn::ProviderWriteFile => peckboard_provider_write_file(encoded),
                HostFn::ProviderReadFile => peckboard_provider_read_file(encoded),
                HostFn::ProviderSpawn => peckboard_provider_spawn(encoded),
                HostFn::ProviderReadLine => peckboard_provider_read_line(encoded),
                HostFn::ProviderKill => peckboard_provider_kill(encoded),
                HostFn::ProviderProbe => peckboard_provider_probe(encoded),
                HostFn::GetPluginSetting => peckboard_get_plugin_setting(encoded),
                HostFn::StorePut => peckboard_store_put(encoded),
                HostFn::StoreGet => peckboard_store_get(encoded),
            }
        }
        .map_err(|error| error.to_string())?;
        let value: serde_json::Value = serde_json::from_str(&output)
            .map_err(|error| format!("host returned invalid json: {error}"))?;
        if let Some(error) = value.get("error").and_then(|value| value.as_str()) {
            return Err(error.to_string());
        }
        Ok(value)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::HostFn;

    pub fn call_host(
        which: HostFn,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        peck_plugin_native_host::call_json(which.name(), input)
    }
}

pub use imp::call_host;
