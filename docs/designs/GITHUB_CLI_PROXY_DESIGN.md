# GitHub CLI proxy with workstation approval

## Goal

Run `gh` in a managed Beam shell using the workstation’s existing GitHub
login. The workstation reviews each API request before sending it to GitHub.
The real credential stays on the workstation. Ordinary Git operations
continue through the [SSH agent relay](SSH_AGENT_PROXY_DESIGN.md).

The first release targets REST and GraphQL requests to GitHub.com, including
common PR and issue workflows. Enable it explicitly on the workstation and
invoke it explicitly on the Beam. GitHub Enterprise, credential helpers for
HTTPS Git, large transfers, and remembered approvals are deferred.

## Feasibility

A mock socket test with `gh` 2.46.0 and a fresh `GH_CONFIG_DIR` confirmed
that `gh api user` and `gh repo view cli/cli --json name` both work over
`http_unix_socket` with an empty auth config. The REST request arrived without
an `Authorization` header and the GraphQL request arrived with an empty one.
With a dummy `GH_TOKEN`, both sent the dummy token. Both used plain HTTP over
the socket with `Host: api.github.com`. The test used fixture responses and
made no GitHub calls. Other `gh` versions and command paths need verification.

On the workstation, `gh auth token --hostname github.com --user <account>`
can retrieve the selected account’s stored credential. The broker can then
make its own HTTPS request, preserving the reviewed API method, path, query,
headers, and body. This gives the broker one outbound request to authorize.
A single `gh` command may issue several such requests.

References are the GitHub CLI manuals for [`gh config`][gh-config],
[`gh api`][gh-api], [`gh auth token`][gh-token], and
[`gh` environment variables][gh-env].

## Request flow

```text
Beam                                                     Workstation
beams gh → gh → HTTP over a Unix socket → beam-bootstrapd
                                                 │
                                       existing SSH bridge
                                                 │
    HTTP response ← beam-bootstrapd ← beamsd → HTTPS → api.github.com
                                         │
                               beams ssh approval menu
```

1. The proposed Beam-side `beams gh` wrapper uses an isolated `GH_CONFIG_DIR`
   with `http_unix_socket` and `GH_HOST=github.com`. It clears inherited
   GitHub token overrides, supplies a fixed nonsecret placeholder only if the
   supported command paths require it, and preserves the caller’s working
   directory, arguments, and stdio. If the managed route is unavailable,
   the invocation fails with a reconnect hint. Regular `gh` remains available
   with the caller’s normal configuration.
2. `beam-bootstrapd` binds a private Unix socket for the managed route.
   Associate the listener with the existing managed session registration and
   its owning bridge. Keep the socket directory private and remove the socket
   when the registration expires. Require an exact managed-session match to
   a ready bridge that advertises the capability. Test the environment seen
   by new and reattached Zellij panes. Treat all same-user Beam processes as
   potential requesters.
3. `beam-bootstrapd` parses a bounded HTTP request and sends a typed proposal
   over the owning bridge. `beamsd` resolves the Beam and bridge from that
   connection, checks local opt-in and eligibility, validates the request, and
   retains an immutable copy of what it would send. The Beam cannot select
   the workstation account or nominate another bridge.
4. `beamsd` adds a GitHub API request to the existing pending request queue.
   The `beams ssh` frontend shows a toast and opens review only on deliberate
   input, following the SSH agent flow. Review shows the Beam, account,
   method, path and query, and meaningful headers and body. For GraphQL, show
   the operation and variables, including the query text. Both queries and
   mutations use `POST /graphql`.
5. **Allow once** consumes the pending request atomically. The broker
   retrieves the pinned account’s token, makes one HTTPS request, and returns
   the status, supported response headers, and body to the waiting socket.
   Denial, timeout, missing approver, and unavailable credentials return a
   concise error to `gh`.

Reuse the routing and approval lifecycle in the
[client services design](CLIENT_SERVICES_DESIGN.md) and the manual review
behavior in the [SSH agent design](SSH_AGENT_PROXY_DESIGN.md). Add a
capability and typed proposal/result messages to `protocol/`. Keep request
and result bodies private to the owning route and the corresponding local
review. Generic request lists and reconnect snapshots carry only summaries.

## Workstation authority and request limits

- Use an explicitly configured GitHub.com account. Resolve credentials in the
  workstation’s local `gh` environment with GitHub token overrides removed so
  an environment token cannot silently override account selection. Retrieve
  the credential after approval and keep it out of logs, arguments, protocol
  messages, and persisted state.
- Accept origin-form HTTP requests for `api.github.com` and construct the
  upstream URL against the fixed `https://api.github.com` origin. Reject
  malformed or ambiguous targets and unsupported methods and headers. Build
  outbound headers from an allowlist of supported API headers. Generate
  authorization, host, and framing locally. Use verified TLS and disable
  automatic redirect following and replay. If GitHub returns a redirect,
  return a clear unsupported-redirect error in the first release.
- Review the exact request that will be sent. Render untrusted text with
  control characters escaped and a scrollable view. If the app cannot
  faithfully review a body or a header that affects request semantics, reject
  the request before prompting. Default to Deny and reuse the input guard.
- Bind one approval to the pending request, account, Beam, bridge generation,
  and deadline. Validate the deciding frontend and apply the first decision
  atomically. Bound pending requests per route and globally. Cancel pending
  work when the caller disconnects, the bridge is lost, or the deadline
  expires. Once dispatch begins, a timeout or disconnect can leave the
  outcome unknown. Surface that state and avoid resubmitting a write.
- Retain the existing 64 KiB NDJSON frame limit. Start with individually
  framed requests and responses, with proposed raw body caps of 16 KiB and
  32 KiB respectively. Check the complete encoded size, accounting for
  base64, metadata, and headers. An oversize response after dispatch is a
  response-delivery error and may follow a successful write. Keep status,
  pagination, content type, and rate-limit headers for supported responses.
- Keep pending bodies in memory only. Audit the Beam, account, request ID,
  method, decision, and upstream status or error class. Omit raw URLs, headers,
  bodies, and response data from audit logs. An approved response becomes
  readable by the Beam, including private data returned by GitHub.

## Implementation plan

1. **Verify CLI behavior.** Extend the local mock test to the oldest and newest
   `gh` versions intended for support. Exercise clean config, the placeholder
   if needed, a missing socket, command auth checks, REST pagination, and
   GraphQL reads and writes. Record the requests generated by representative
   `gh pr view`, `gh pr create`, and issue workflows. Identify command paths
   that connect outside the configured socket and keep them outside the
   supported surface. Verify on a logged-in workstation that the daemon can
   retrieve the configured account’s token without interactive login or
   printing it.
2. **Wire the socket and bridge.** Add the advertised capability, typed
   request/result/cancel messages, the managed Unix socket listener, and the
   wrapper. Use a well-tested HTTP parser for the listener and accept one
   request per connection initially. Exercise transport with a fake
   workstation handler. Cover
   oversized and malformed HTTP, frame boundaries, old peers, missing routes,
   Zellij environment, two workstations on one Beam, and reconnects.
3. **Add workstation review and dispatch.** Extend `client/src/clientd.rs`
   and the `beams ssh` approval UI with the new request kind. Add a
   workstation-only credential source and HTTPS executor. Use mock
   credentials and an injectable upstream in tests to prove that the exact
   approved request goes out once, that inbound authorization is discarded,
   and that the token stays out of frames and logs. Cover competing approvals,
   denial, timeout, disconnect, wrong-frontend decisions, redirect handling,
   and response-delivery failures after dispatch.
4. **Validate and document the opt-in release.** In a disposable Beam, use
   a test repository to approve an authenticated read and one PR or issue
   mutation, deny another mutation, and confirm that the denied operation has
   no upstream effect. Verify no approved request is replayed after reconnect
   and the Beam can run the supported workflows without GitHub credentials.
   Record prompt counts, response-size limitations, supported `gh` versions,
   and setup and troubleshooting in the client and bootstrap READMEs.

[gh-config]: https://cli.github.com/manual/gh_config
[gh-api]: https://cli.github.com/manual/gh_api
[gh-token]: https://cli.github.com/manual/gh_auth_token
[gh-env]: https://cli.github.com/manual/gh_help_environment
