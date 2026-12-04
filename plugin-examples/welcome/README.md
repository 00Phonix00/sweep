# welcome

Example Sweep plugin built with `sweep-pdk`.

- Greets players with `Welcome to the network, <name>!` on their first join (`connected` with `previous: null`), staying silent on later backend switches.
- Adds `/hello` (no permission required) replying `Hello, <name>! You are on <server>.`
- Responds to `tab_complete` for `/hello` with no suggestions.

## Build

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy `target/wasm32-unknown-unknown/release/welcome.wasm` into Sweep's `plugins/` folder.
