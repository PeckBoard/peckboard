;; `handle` creates 50,000 handles of a resource the component defines
;; itself (`resource.new`) and never drops one. Such handles live in
;; Wasmtime's per-instance handle tables, not in the host `ResourceTable`
;; (capped by `MAX_RESOURCE_HANDLES`); the store's component-handle cap
;; (`MAX_COMPONENT_HANDLES`, 10,000) must stop the loop with a trap instead
;; of letting host memory grow until the deadline. Wasmtime's default cap
;; (100,000) would let all 50,000 through.
(component
  (type $r (resource (rep i32)))
  (core func $new (canon resource.new $r))
  (core module $m
    (import "r" "new" (func $new (param i32) (result i32)))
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
      (local $n i32)
      (loop $more
        (drop (call $new (local.get $n)))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))
        (br_if $more (i32.lt_u (local.get $n) (i32.const 50000))))
      (i32.store8 (i32.const 16) (i32.const 0))
      (i32.store (i32.const 20) (i32.const 64))
      (i32.store (i32.const 24) (i32.const 0))
      (i32.const 16))
    (func (export "shutdown"))
  )
  (core instance $r_core (export "new" (func $new)))
  (core instance $i (instantiate $m (with "r" (instance $r_core))))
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
