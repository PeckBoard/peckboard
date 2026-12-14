//! The WebAssembly feature set of the plugin runtime's engine, shared so
//! that `peck-plugin check` validates a component exactly as the runtime
//! will compile it.

use wasmparser::WasmFeatures;

/// The WebAssembly features the plugin runtime's Wasmtime engine accepts.
///
/// Wasmtime 51 with Cranelift starts from WebAssembly 3.0 plus wide
/// arithmetic, adds the component model, and (built without its `gc`,
/// `threads` and `component-model-async` features, as the runtime is)
/// removes GC types, exceptions, threads (shared memories) and async
/// component functions. The runtime's `features_match_the_engine` test
/// compiles probe components to keep this in step with the engine.
pub fn engine_features() -> WasmFeatures {
    let mut f = WasmFeatures::WASM3 | WasmFeatures::WIDE_ARITHMETIC | WasmFeatures::COMPONENT_MODEL;
    f.remove(
        WasmFeatures::GC_TYPES
            | WasmFeatures::EXCEPTIONS
            | WasmFeatures::THREADS
            | WasmFeatures::SHARED_EVERYTHING_THREADS
            | WasmFeatures::CM_ASYNC,
    );
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_and_gc_types_are_off() {
        let f = engine_features();
        assert!(f.component_model() && f.simd() && f.reference_types());
        assert!(!f.threads() && !f.gc_types() && !f.exceptions() && !f.cm_async());
    }
}
