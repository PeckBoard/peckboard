;; `handle` creates 50,000 WASI pollables (`subscribe-duration`) and never
;; drops one. Each lives in the instance's host resource table, outside the
;; memory budget; the table's cap must stop the loop with a trap instead of
;; letting host memory grow.
(component
  (import "wasi:io/poll@0.2.6" (instance $poll
    (export "pollable" (type (sub resource)))
  ))
  (alias export $poll "pollable" (type $pollable))
  (import "wasi:clocks/monotonic-clock@0.2.6" (instance $clock
    (alias outer 1 $pollable (type $p))
    (export "pollable" (type $pe (eq $p)))
    (export "subscribe-duration" (func (param "when" u64) (result (own $pe))))
  ))
  (core func $subscribe (canon lower (func $clock "subscribe-duration")))
  (core module $m
    (import "clock" "subscribe-duration" (func $subscribe (param i64) (result i32)))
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
        (drop (call $subscribe (i64.const 1000000000)))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))
        (br_if $more (i32.lt_u (local.get $n) (i32.const 50000))))
      (i32.store8 (i32.const 16) (i32.const 0))
      (i32.store (i32.const 20) (i32.const 64))
      (i32.store (i32.const 24) (i32.const 0))
      (i32.const 16))
    (func (export "shutdown"))
  )
  (core instance $clock_core (export "subscribe-duration" (func $subscribe)))
  (core instance $i (instantiate $m (with "clock" (instance $clock_core))))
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
