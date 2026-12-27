# Updates from a private repo

`hived` looks for a new release on GitHub at its start and every 6 hours. While the repo is private, each machine needs its own read-only GitHub token.

## Make the token

1. On GitHub, open **Settings > Developer settings > Personal access tokens > Fine-grained tokens**.
2. Click **Generate new token**. Use one token per machine, and name it after the machine.
3. Set an end date.
4. Under **Repository access**, choose **Only select repositories** and select this repo only.
5. Under **Permissions**, set **Contents** to **Read-only**. GitHub adds **Metadata: Read-only** itself. Add nothing else.
6. Copy the token. GitHub shows it only once.

## Give it to hived

1. Set this variable for the `hived` service, in a file that only its user can read:

   ```
   HIVED_RELEASE_TOKEN=<the token>
   ```

2. Restart `hived`. It reads the variable only at its start.
3. Open **Settings > Machines** and check for updates. The error is gone when the token works.

`hived` sends the token only to `https://api.github.com`. It does not send it to a redirect target, to another host in `HIVED_RELEASE_URL`, or to a program that it starts.

## Replace it

1. Make a new token before the old one ends.
2. Put the new value in the same file and restart `hived`.
3. Check for updates, then delete the old token on GitHub.

## Messages

- `No release found. A private repo needs HIVED_RELEASE_TOKEN.`: the variable is not set, or there is no release yet.
- `GitHub refused HIVED_RELEASE_TOKEN.`: the token is wrong, has ended, or lacks the permission. GitHub also answers this way when there are too many requests; then try again later.
- `release check failed: http status: 404` with a token: the token does not cover this repo, or there is no release yet.
