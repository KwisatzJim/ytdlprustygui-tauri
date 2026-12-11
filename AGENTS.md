# Contributor guidance

The Rust backend lives in `src`. The HTML, CSS and plain JavaScript frontend lives in `frontend`.

Run `cargo test --locked --lib` and `node --test tests/*.test.cjs` from the repository root. Use test stubs and temporary directories for process and settings tests. Validate packaging without accessing personal browser profiles or contacting a real download service.
