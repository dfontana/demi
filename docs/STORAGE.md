# Build output and cache cleanup

Keep build output outside the working copy so jj doesn't snapshot it. Never share a Cargo target across distinct working copies: a build can reuse binaries from the wrong source tree.

## Configure build output

Demi supplies `DEMI_CACHE_DIR` on headless, resumed and attached launches that have a jj working copy. Members of a Demi workspace share its directory under `$XDG_CACHE_HOME/demi/ws/<workspace-id>`. Other workers in jj get a directory under `$XDG_CACHE_HOME/demi/repo/` keyed by their canonical checkout root, not the shared store. Directors and non-jj launches don't get a cache directory.

The variable gives tools a location; it does not route Cargo or temporary files on its own. To set a separate Cargo target for each working copy, add this to [Demi's config](OPERATIONS.md#configuration-and-state):

```toml
[launch.env]
CARGO_TARGET_DIR = "{cache}/target"
```

A matching `[repos."<absolute path>".env]` can override a global entry. For a managed workspace it matches the owning repo path; for an unmanaged checkout it matches that checkout's canonical root. A template without the needed location is skipped (and not inherited unless dispatch supplies its own value). Changes take effect for new processes after restarting the daemon. In a shell outside Demi, configure a distinct target yourself.

## Clean up safely

Ordinary agent removal and a keep-directory forget keep the build directory. An eligible destructive workspace forget (`demi forget <creator> --delete-dir` or combined agent removal) also attempts to delete that workspace's cache. Shared-checkout caches are left to the owner.

Before deleting old build output manually, confirm the exact directory and ensure no agent, attachment or out-of-band build is using it. Keep source, review evidence and backups outside disposable build directories. An environment template is not an enforced filesystem boundary, disk quota or automatic eviction policy.
