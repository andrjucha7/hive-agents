# Sign-ins

## Which there are

| Sign-in | Who uses it | How long it lasts |
|---|---|---|
| Cloudflare Access, if hived is behind it | A browser, before it reaches hived | As set in Access: **Session Duration** of the application or policy |
| Access service token | The Mac app, and a member machine that reads the global settings | Until its end date in Cloudflare |
| Passkey (hived's own sign-in) | Each browser and each Mac app, once per machine | 30 days after its last use, 90 days at most |
| Sync key ([docs/sync-key.md](sync-key.md)) | A member machine | Until you revoke it |

Behind Access, both are needed: Access first, then the passkey or the sync key.

## The passkey sign-in

- Each request and each open window or terminal is a use. hived writes it down about once an hour.
- 90 days after its start it ends, also when it is in use. Open terminals close; the shells in them run on.
- A sign-in from before this rule keeps its old end, at most 12 hours after its start.
- If the clock of the machine was set back, hived refuses the sign-ins that began or were used "in the future". They work again when the clock is right.
- **Settings > Security** lists the signed-in devices. You can sign out one or all of them. That closes their connections at once.

## What must be let through

**Firewall**

- No open port for hived: it listens on `127.0.0.1` only. A tunnel or a proxy on the machine connects to it.
- Out, for `cloudflared`: port 7844, TCP and UDP.
- Out, for hived behind Access: HTTPS to your team's Access address. hived reads the keys there that sign the Access tokens.

**Access and any other proxy**

- WebSockets, for `/api/ws/`.
- The headers `Host`, `Origin`, `Authorization`, `Cookie` and `Cf-Access-Jwt-Assertion`, and `Set-Cookie` in the answers, unchanged.
- For service tokens: a policy with the action **Service Auth** that includes the token.

`CF_ACCESS_TEAM` and `CF_ACCESS_AUD` of hived must name the team and the application that the browser signs in to.

## The app asks for a sign-in all the time

1. Read which sign-in it asks for. "Your sign-in to …" is the passkey. "Cloudflare Access" is Access.
2. Access in a browser: look at its **Session Duration**. A short one ends often.
3. Access in the Mac app: look at the token in **Settings > Security**, its end date in Cloudflare, and the **Service Auth** policy.
4. Passkey: open **Settings > Security**. If this device is not in the list after a sign-in, someone signed it out.
5. Passkey in a browser: check that it keeps cookies for this address. A private window forgets them when you close it.
6. Check the clock of the machine: `timedatectl`.
7. Check that the address in the browser is always the same. Each address has its own sign-in.
8. Check that hived keeps its database: with a new `HIVED_DB` all sign-ins are gone.
