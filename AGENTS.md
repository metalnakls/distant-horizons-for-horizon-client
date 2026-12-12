Read the [system guide](README.md) before editing the terrain bridge.
The `builtin_lod` hook releases the shared renderer on `poll_remote` at the start of `update_world`,
before `prepare_lod` can claim it. Keep both paths mutually exclusive.
