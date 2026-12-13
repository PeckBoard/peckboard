;; Imports a function the contract interface does not have.
(component
  (import "peckboard:plugin/store@1.0.0" (instance
    (export "store-nuke" (func (param "input" string) (result (result string (error string)))))
  ))
)
