# Set up a member machine

A member machine reads the global settings from the coordinator. It signs in with a sync key. A sync key can only read the global settings (`GET /api/config/global`).

## On the coordinator

1. Run `hived sync-token create <name>`. Use one name per member machine, for example `laptop`.
   If the daemon runs with its own `HIVED_DB`, set the same `HIVED_DB` for this command.
2. Copy the key. It starts with `hive_sync_` and is shown only once.

## On the member

1. Set these variables for the `hived` service, in a file that only its user can read:

   ```
   HIVED_COORDINATOR=https://hive.example.com
   HIVED_COORDINATOR_TOKEN=<the key>
   ```

2. If the coordinator is behind Cloudflare Access, also set `CF_ACCESS_CLIENT_ID` and `CF_ACCESS_CLIENT_SECRET` to an Access service token.
3. Restart `hived`.
4. Open `/api/config/sync` on the member. `stale` is `false` and `error` is `null` when the sync works.

## Later

- `hived sync-token list` shows each key's name, when it was made and when it was last used.
- `hived sync-token revoke <name>` ends a key at once. The member keeps the settings it has and shows `the coordinator refused the sync key`.
- To replace a key, revoke it, create it again and update the member.
- The activity history records each key that is created or revoked, by name only.
