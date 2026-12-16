# Debug Session: invalid-free-build
- **Status**: [OPEN]
- **progress_status**: collecting
- **Issue**: Large build aborts with macOS malloc invalid-free diagnostic after hours; expected graceful completion or recoverable error.
- **Evidence Source**: HTTP Debug Server
- **Evidence Directory**: /tmp/pii-graph-invalid-free
- **Debug Server**: pending startup
- **Log File**: /tmp/pii-graph-invalid-free/trae-debug-log-default.ndjson

## Reproduction Steps
1. Start a large release build using the reported input root and 8 threads.
2. Observe the allocator diagnostic and process abort, if reproducible.
3. Compare runtime allocator diagnostics and bounded build-stage events before and after any fix.

## Hypotheses & Verification
| ID | Hypothesis | Likelihood | Effort | Evidence |
|----|------------|------------|--------|----------|
| A | Lifetime or ownership mismatch in multithreaded parsing/copying | High | Medium | Allocation trace implicates parser/copy call chain |
| B | Buffer capacity/index mismatch during segment encoding | High | Medium | Trace reaches encode buffer growth or memcopy |
| C | Third-party decompression/FFI ownership mismatch | Medium | Medium | Native frames or allocator trace implicate dependency boundary |
| D | Filesystem generation-switch cleanup races with readers | Medium | Low | Trace/activity coincides with reset or generation cleanup |
| E | External termination, memory pressure, or unrelated abort | Low | Low | System termination evidence without allocation failure path |

## Log Evidence
- Native report `pii-graph-2026-12-16-012014.ips`, pid 84868: `SIGABRT`, `abort() called`; no external killer.
- Faulting thread: `malloc_report -> parse::detect::detect -> scan_text -> field_to_entities -> rows_of -> DelimParser::feed`.
- Main thread waits on the parse-channel receive; other active worker frames are inside `detect`, `norm_phone`, or `norm_id`.
- Native report records `MALLOC 22.3G` virtual region. No decompression/calamine, sort, or generation-cleanup frame appears in the captured stack.
- Source audit: no `unsafe`, raw-pointer memory operation, manual allocator, or transmute in `src`.
- Instrumentation compiles with `cargo check`; only scoped stage counters are added, no business-logic edits.

## Verification Conclusion
Pending allocator-diagnostic reproduction. Native stack localizes detection site but cannot establish the original heap writer.

## Final Evidence Gate
- **Evidence Sources**: /tmp/pii-graph-invalid-free/trae-debug-log-default.ndjson; /Users/51pwn/Library/Logs/DiagnosticReports/pii-graph-2026-12-16-012014.ips
- **progress_status**: collecting
- **Hypothesis Conclusions**: A INCONCLUSIVE (detect stack observed); B INCONCLUSIVE; C not supported by stack, pending allocator trace; D not supported by stack, pending stage events; E REJECTED (self SIGABRT).
