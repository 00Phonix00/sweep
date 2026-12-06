# Server Switching

Sweep parses only the packets it needs (handshake, login, selected configuration and play packets, and chat commands) and relays everything else unchanged.

## Normal Switching

Standard server switching uses the configuration phase introduced in Minecraft 1.20.2:

1. Sweep connects to and logs into the destination backend first.
2. Sweep sends *Start Configuration* to the client.
3. Once the client acknowledges, Sweep replays the client's settings and brand to the new backend and relays packets between the client and the new server.

Because the new backend sends a fresh world during its configuration and join sequence, no dimension tricks are required.

## Seamless, Screen-Free Switching

When `seamless_switch = true` in `sweep.toml`, Sweep avoids sending the client back through the configuration and terrain loading screens whenever possible:

1. Sweep runs the new backend's configuration phase directly on the proxy without putting the client into configuration state.
2. It compares the new backend's registries, tags, and feature flags against what the client already has, ignoring the order Paper happens to send them in.
3. If they match and the new server spawns the player in the same dimension, the client keeps its existing world and Sweep:
   - unloads the old server's chunks and entities, and removes its effects, scoreboards, tab entries, boss bars, and title;
   - applies the state carried by the new server's join packet (such as game mode and view distance) without forwarding the join packet itself (which would trigger the terrain screen);
   - swaps the player's entity ID in every packet that carries entity IDs, since each backend assigns its own entity ID while the client keeps its original one.

## Automatic Fallback and Limitations

- **Mismatched world state:** if registries, tags, or feature flags differ (for example across different Minecraft versions or different datapacks), Sweep automatically falls back to a normal switch.
- **Interactive configuration packets:** if the new server asks for something the player must answer during configuration (a resource pack, dialog, or code of conduct), Sweep automatically falls back to a normal switch.
- **Dimension changes:** switching to a different dimension still displays the terrain screen, just like entering a portal.
- **Version coverage:** screen-free switching covers all supported versions: Minecraft 1.20.2–26.3 (protocols 764–777). Protocol tables for 1.20.2–26.2 are generated from [minecraft-data](https://github.com/PrismarineJS/minecraft-data) by `tools/gen_packets.py`, and 26.3 (`777`) is extracted directly from Mojang's official `server-26.3.jar`.
- **Testing scope:** screen-free switching was tested on Minecraft 1.21.11; other versions rely on the generated packet layout tables and are untested.
