Read the [system guide](README.md) before editing the terrain bridge.
The `builtin_lod` hook releases the shared renderer on `poll_remote` at the start of `update_world`,
before `prepare_lod` can claim it. Keep both paths mutually exclusive.

## MCR pushes

W authorizes automatic fast-forward pushes after each commit and a sync
check at the end of each turn for this project, including all its mods.
This covers metalnakls-owned public and private repositories and forks.
Verify the outgoing commits and the live destination before pushing, then
verify the remote tip. Use the existing named branch on the owned remote.
If HEAD is detached, the destination is unclear, or earlier unpublished
work lacks approval, keep the commits local and report the blocker.
Never push to third-party upstreams or force-push. Branch creation, tags,
PRs, Pages deployments and releases require separate approval.
