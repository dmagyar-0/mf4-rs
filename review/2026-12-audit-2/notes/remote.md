# REMOTE READS AND UNREAD CODE (REM), commit 43ebfe7
Scripts: `work/remote/js/{t1,t2,hang}.cjs` (Node 22 on a copy of the built package, local HTTP server in `lib.cjs`), `work/remote/rs` (Rust, `http`).
(in progress)

## REM-1 TypeScript: a conversion link past the end of the file blocks the event loop for ~17 s
