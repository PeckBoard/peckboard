//! The host side of the contract: one async method per import.
//!
//! The server implements [`HostApi`] over its existing host operations. The
//! runtime never calls it directly: every call goes through the capability
//! [`Guard`](crate::guard::Guard) first. Methods default to "not available
//! on this host", so a test host implements only what it needs.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use peckboard_plugin_manifest::Import;

use crate::broker::HttpPermit;
use crate::cancel::CancelToken;
use crate::network::Target;

/// Result of a host function: JSON on success, a message on failure.
pub type HostResult = Result<String, String>;

/// Future returned by host methods.
pub type HostFuture<'a> = Pin<Box<dyn Future<Output = HostResult> + Send + 'a>>;

/// One plugin call (hook delivery), shared by its host calls.
#[derive(Debug)]
pub struct CallInfo {
    /// Plugin id.
    pub plugin_id: Arc<str>,
    /// Call id, unique per plugin load.
    pub call_id: u64,
    /// Hook being delivered.
    pub hook: String,
    /// Caller identity and scope (the server's `InvocationContext` /
    /// `UserContext`), attached by the caller. `None` for schedules and
    /// notifications, which carry only the plugin's identity.
    pub context: Option<serde_json::Value>,
    /// Wall-clock deadline of the call.
    pub deadline: Instant,
}

/// Everything a host method learns about the call it serves.
#[derive(Debug)]
pub struct HostCx {
    /// The plugin call.
    pub call: Arc<CallInfo>,
    /// Fires on deadline, caller drop or unload.
    pub cancel: CancelToken,
    /// The import being served.
    pub import: Import,
    /// `http-request` only: the checked target; connect only to its addresses.
    pub http: Option<Target>,
    /// `http-request` only: the broker permit; reserve buffered bytes on it
    /// while reading the response.
    pub http_permit: Option<HttpPermit>,
}

macro_rules! define_host_api {
    ($(($variant:ident, $method:ident, $iface:literal, $func:literal, $cap:expr),)*) => {
        /// Host operations behind the contract imports. Implementations must
        /// watch [`HostCx::cancel`] in long operations.
        pub trait HostApi: Send + Sync + 'static {
            $(
                #[doc = concat!("`", $iface, "#", $func, "`.")]
                fn $method<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
                    self.unhandled(cx, input)
                }
            )*

            /// Fallback for every method not implemented.
            fn unhandled<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
                let name = cx.import.to_string();
                Box::pin(async move { Err(format!("{name} is not available on this host")) })
            }

            /// Current value of one of the plugin's settings, for policy
            /// decisions (origins named by a network grant). Not an import.
            fn setting_value<'a>(
                &'a self,
                _plugin_id: &'a str,
                _key: &'a str,
            ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
                Box::pin(async { None })
            }

            /// Current entries of one of the plugin's list settings (a
            /// `string_list`: each string; a `key_value_list`: each value),
            /// for origins named by a network grant's `origin_list_settings`.
            /// Not an import.
            fn setting_list<'a>(
                &'a self,
                _plugin_id: &'a str,
                _key: &'a str,
            ) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
                Box::pin(async { Vec::new() })
            }

            /// The directory of a Peckboard folder, by id, for an exec
            /// request's `folder_id` (capability `exec-folders`): `None` when
            /// the host knows no such folder. The guard checks the id and
            /// names the folder in the audit line; the host resolves it
            /// again when it runs the program. Not an import.
            fn folder_path<'a>(
                &'a self,
                _folder_id: &'a str,
            ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
                Box::pin(async { None })
            }
        }

        pub(crate) fn dispatch<'a>(api: &'a dyn HostApi, cx: &'a HostCx, input: String) -> HostFuture<'a> {
            match cx.import {
                $(Import::$variant => api.$method(cx, input),)*
            }
        }
    };
}

peckboard_plugin_manifest::for_each_import!(define_host_api);

/// A host that answers every import with `{"stub":true}` (the `load`
/// example, smoke checks).
#[derive(Debug, Default)]
pub struct StubHost;

impl HostApi for StubHost {
    fn unhandled<'a>(&'a self, _cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        Box::pin(async { Ok(r#"{"stub":true}"#.to_string()) })
    }
}
