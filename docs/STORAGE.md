# Build output and cache cleanup

Keep build output outside the working copy so jj doesn't snapshot it. Never share a Cargo target across distinct working copies: a build can reuse binaries from the wrong source tree.

## Configure build output

Demi prepares a disposable scope at admitted launch, not while dispatch is queued. Scoped headless, resumed and attached launches get `DEMI_CACHE_DIR` under `$XDG_CACHE_HOME/demi/scopes/v1/` (default `~/.cache/demi/scopes/v1/`). Registered members share their workspace's scope. Other workers in jj get a scope keyed by their canonical working-copy root, not the shared store. Directors and non-jj launches have no scope.

Cargo's final and intermediate output default to `$DEMI_CACHE_DIR/target`. Put disposable test output in `$DEMI_SCRATCH_DIR`. Temp-aware tools get scoped `TMPDIR`, `TMP` and `TEMP` by default; Demi's sockets, `CARGO_HOME` and shared package downloads are separate.

To override a protected path, use [Demi's config](OPERATIONS.md#configuration-and-state). A matching repo setting wins over `[launch.env]` and scoped defaults. For a managed workspace it matches the owning repo path; for an external checkout it matches that checkout's canonical root. For example:

```toml
[repos."/absolute/path/to/repo".env]
CARGO_TARGET_DIR = "{cache}/validation-target"
```

`{cache}` expands to the current scope. Protected Cargo and temp overrides must resolve inside it without symlinks or parent traversal; an explicit temp override must already exist. Dispatch and inherited settings do not override scoped routing. If a tool needs system temp, set `system_temp = true` in `[launch]` or the matching `[repos."<absolute path>"]` table rather than setting a temp override there. This preserves unrelated inherited temp, not paths inside the managed namespace or within an inherited Demi cache or scratch path. Restart the daemon for config changes; already-running processes keep their environment.

Use a separate target in shells outside Demi: pointing a shell at a Demi scope does not register its writer. Keep source, review evidence and backups outside disposable output. Launch routing is not a shell sandbox, disk quota or automatic eviction policy.

## Clean up safely

List registered scopes and preview by exact ID:

```sh
demi repair cache ls
scope_id='replace-with-an-id-from-the-list'
demi repair cache prune "$scope_id"
```

Review the checkout and clear any blockers before applying separately:

```sh
demi repair cache prune "$scope_id" --apply
```

Prune preserves source, sessions, logs and durable state. Stop live and queued users, return attach leases, and ensure no out-of-band builds are using the scope. Idle Pi still blocks prune; external checkouts also require clearing dormant agent claims. After a successful prune, the next scoped launch starts cold.

Removing an agent with `--keep-workspace` leaves its cache separately addressable. By default, removing an eligible workspace creator also tries to delete its independently verified cache. If cache deletion is partial, resolve the obstruction and explicitly retry the same scope; don't remove proof files or mount other storage into a disposable scope. Demi refuses a substituted path and does not list, migrate, adopt, scan for cleanup, or delete unmanaged directories.

Use the matching CLI with the daemon: `demi repair cache ls` uses `cache.list`, and its JSON now returns only `entries`, which older storage CLIs cannot decode against the new daemon.
