//! Rust guest SDK for Peckboard plugins.
//!
//! A plugin is a WebAssembly component for the world
//! `peckboard:plugin@1.0.0` (`../wit/plugin.wit`), built for
//! `wasm32-wasip2` and packed with its manifest by `peck-plugin pack`.
//!
//! ```ignore
//! use peckboard_plugin_sdk::{Plugin, Verdict, export_plugin, host};
//!
//! struct Notes;
//!
//! impl Plugin for Notes {
//!     fn handle(hook: String, payload: String) -> Result<String, String> {
//!         let input: serde_json::Value = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
//!         host::store_put(&serde_json::json!({"collection": "notes", "key": "last", "value": input}))?;
//!         Ok(Verdict::skip().to_json())
//!     }
//! }
//!
//! export_plugin!(Notes);
//! ```
//!
//! Host functions live in [`host`], one function per contract import,
//! named after today's `peckboard_*` host functions without the prefix
//! (`host::store_put`, `host::http_request`, …). Each takes any
//! serializable input, returns the parsed JSON reply, and turns an error
//! (a denial, a failed operation, or an `{"error": …}` reply) into
//! `Err(String)`. Only the functions a plugin calls end up as imports of
//! its component, so `peck-plugin check` compares exactly those with the
//! manifest's capabilities.
//!
//! On a native target (`cargo test`) host calls go to the per-thread
//! handler installed with [`host::mock::set`].

extern crate self as peckboard_plugin_sdk;

pub mod host;
mod verdict;

pub use verdict::Verdict;

#[doc(hidden)]
pub use wit_bindgen as __wit_bindgen;

/// Bindings generated from the contract WIT. Plugins normally use
/// [`host`] and [`export_plugin!`] instead.
#[allow(missing_docs, clippy::all)]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../wit",
        world: "plugin",
        pub_export_macro: true,
        export_macro_name: "__export_plugin_world",
        default_bindings_module: "peckboard_plugin_sdk::bindings",
        runtime_path: "peckboard_plugin_sdk::__wit_bindgen::rt",
    });
}

/// What a plugin implements. Mirrors the world's exports.
pub trait Plugin {
    /// Called once per instance before its first [`Plugin::handle`]. An
    /// error discards the instance and fails the call that needed it.
    fn setup() -> Result<(), String> {
        Ok(())
    }

    /// One hook delivery. `payload` and the success value are JSON; hooks
    /// that expect a verdict take [`Verdict::to_json`].
    fn handle(hook: String, payload: String) -> Result<String, String>;

    /// Called before an idle instance is dropped at unload (best effort).
    fn shutdown() {}
}

/// Export a [`Plugin`] implementation as the component's `setup`, `handle`
/// and `shutdown`. Use once per plugin crate (a `cdylib`). The crate must
/// depend on this SDK under its own name, `peckboard-plugin-sdk`.
#[macro_export]
macro_rules! export_plugin {
    ($ty:ident) => {
        impl $crate::bindings::Guest for $ty {
            fn setup() -> ::core::result::Result<(), ::std::string::String> {
                <$ty as $crate::Plugin>::setup()
            }
            fn handle(
                hook: ::std::string::String,
                payload: ::std::string::String,
            ) -> ::core::result::Result<::std::string::String, ::std::string::String> {
                <$ty as $crate::Plugin>::handle(hook, payload)
            }
            fn shutdown() {
                <$ty as $crate::Plugin>::shutdown()
            }
        }
        $crate::bindings::__export_plugin_world!($ty with_types_in $crate::bindings);
    };
}
