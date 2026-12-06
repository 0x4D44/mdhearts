// Bot worker for the web build. It loads the same wasm module as the page; the Rust
// `main` notices it is running in a worker (no `window`) and serves bot jobs posted by
// the page, so the UI never freezes while a bot thinks.
import init from "./mdhearts.js";

init().catch((e) => {
    console.error("MDHearts bot worker failed to start", e);
    throw e;
});
