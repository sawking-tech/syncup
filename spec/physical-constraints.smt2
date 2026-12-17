; Formal SMT-LIB 2 specification of stage constraints (C1, C3, C6)
; for a breaking single-consumer configuration update.
;
; Run with: z3 spec/physical-constraints.smt2

(declare-const stage_root Int)
(declare-const stage_core Int)
(declare-const stage_module_code Int)
(declare-const stage_module_cfg Int)
(declare-const stage_app Int)

; Hard dependency DAG constraints (C3: dependency before consumer)
(assert (= stage_root 0))
(assert (< stage_root stage_core))
(assert (< stage_core stage_module_code))
(assert (< stage_module_code stage_app))

; C6 (Green gated prefix on a breaking dependency/config bump):
; Every gated stage runs repository verification, so a breaking config change
; and its sole consumer's code migration must land in the same stage.
(assert (= stage_module_cfg stage_module_code))

; Case 1: Global hoist forces the single-consumer config into stage 0 (root).
(push)
(assert (= stage_module_cfg stage_root))
(check-sat) ; Expected: unsat
(pop)

; Case 2: Consumer-coupled placement places the config with its consumer stage.
(push)
(assert (>= stage_module_cfg 0))
(check-sat) ; Expected: sat
(pop)
