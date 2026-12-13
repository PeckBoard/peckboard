;; Imports jco's host-backed console, as a QuickJS build does when its code
;; names `console` and the SDK's shim is not injected. Never linked.
(component
  (import "jco:node/console@0.1.0" (instance
    (export "log" (func (param "msg" string)))
  ))
)
