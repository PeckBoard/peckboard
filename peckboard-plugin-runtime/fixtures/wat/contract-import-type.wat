;; A contract import (`peckboard:plugin/log`) that carries a resource type
;; next to its function. The contract interfaces export functions only.
;; Shared fixture: `peck-plugin check` and the runtime's load must both
;; refuse it with the same violation (before, check accepted it and load
;; refused it as an unknown function).
(component
  (import "peckboard:plugin/log@1.0.0" (instance
    (export "handle-type" (type (sub resource)))
    (export "log" (func (param "input" string) (result (result string (error string)))))
  ))
  (core module $m
    (memory (export "memory") 1)
    (global $bump (mut i32) (i32.const 4096))
    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      (local.set $p
        (i32.and (i32.add (global.get $bump) (i32.const 7)) (i32.const -8)))
      (global.set $bump (i32.add (local.get $p) (local.get 3)))
      (local.get $p))
    (func (export "setup") (result i32)
      (i32.store8 (i32.const 0) (i32.const 0))
      (i32.const 0))
    (func (export "handle") (param i32 i32 i32 i32) (result i32)
      (i32.store8 (i32.const 16) (i32.const 0))
      (i32.store (i32.const 20) (i32.const 64))
      (i32.store (i32.const 24) (i32.const 0))
      (i32.const 16))
    (func (export "shutdown"))
  )
  (core instance $i (instantiate $m))
  (func (export "setup") (result (result (error string)))
    (canon lift (core func $i "setup") (memory (core memory $i "memory"))))
  (func (export "handle")
    (param "hook" string) (param "payload" string)
    (result (result string (error string)))
    (canon lift (core func $i "handle") (memory (core memory $i "memory"))
      (realloc (core func $i "realloc"))))
  (func (export "shutdown")
    (canon lift (core func $i "shutdown")))
)
