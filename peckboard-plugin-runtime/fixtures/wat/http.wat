;; Imports wasi:http, which the runtime never links.
(component
  (import "wasi:http/outgoing-handler@0.2.6" (instance
    (export "handle" (func))
  ))
)
