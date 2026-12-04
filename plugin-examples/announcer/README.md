# announcer

Example Sweep plugin built with `sweep-pdk` (API 1.1).

- Schedules a repeating timer (`schedule_every`) that broadcasts the next announcement every `interval` seconds (data key `"interval"`, default `300`).
- Cycles through the configured list of messages (data key `"messages"`, defaulting to 3 sample `&`-colored lines).
- Adds `/announcer [list|add <text>|remove <n>|interval <secs>]` (requires `announcer.admin`, or console) with tab completion.

## Build

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy `target/wasm32-unknown-unknown/release/announcer.wasm` into Sweep's `plugins/` folder.
