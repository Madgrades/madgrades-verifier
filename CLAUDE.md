# madgrades-verifier repo rules for coding agents

Declarative end-to-end data accuracy verifier for Madgrades.

These rules exist so a fix lands in the shared mechanism, not in one place
while the same thing is done differently elsewhere. Read
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) before changing how data
flows. Area rules in `.claude/rules/` load when you touch those files.
Hooks in `.claude/settings.json` run the fast checks when you stop and block
edits to generated code and merged migrations. `AGENTS.md` is a symlink to
this file, for agents that read that name.

## Layout
{{TODO: one line per top-level folder: what it is.}}
- Generated code (listed in `.claude/protected-paths`) is gitignored. Never
  hand-edit or commit it.

## Environments
There are two: local and production. No staging until there are many users;
then it gets its own cloud project.
- Local: {{TODO: the one command that runs the whole stack locally}}. Tests
  run on the same hermetic stack (docs/TESTING.md). Nothing local reaches
  production.
- Production: {{TODO: hosts and services}}. Deploy steps:
  [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md). Only the coordinator deploys.
- No destructive SQL against production: it holds real users' data. Never
  delete users' data to simplify a change; propose a non-destructive way.
- Each worktree uses its own build output for test runs you report on.
  `scripts/dev/agent-worktree.sh` makes a worktree and prunes idle ones.

## Language rules
- rust: `.claude/rules/rust.md` (loads when you touch those files)
- proto: `.claude/rules/proto.md` (loads when you touch those files)

## Tracking work
- GitHub issues on `{{TODO: owner/repo}}` are the only tracker: bugs, tasks,
  owner requests and ideas. No to-do lists or backlogs in the repo.
- Every task the owner asks for gets an issue before work starts. Comment
  progress and outcomes there; reference it from branches and commits
  (`Fixes #N`, `Refs #N`).
- Issue type: exactly one of Bug, Task or Feature. Labels: one or more
  `area:`, one priority, a severity for bugs, kind labels as needed, one
  `agent:` worker label. `.github/labels.tsv` lists them all.
- Priority is the commitment: `P0` drop everything (bugs within a day),
  `P1` next (bugs within a week), `P2` and `P3` are backlog, not committed.
  Severity says how bad: `S0` data exposure, account takeover, data loss or
  down for everyone; `S1` serious harm to some users or a core flow broken;
  `S2` limited harm or a workaround; `S3` minor.
- Ideas are Feature issues labeled `idea` and `needs decision`. Not
  committed; they need requirements and the owner's go first. Agents never
  pick up an `idea` issue.
- Anything that needs a human decision is a `needs decision` issue assigned
  to the owner with a recommendation in the body.
- Close an issue when the PR that fixes it merges. An issue that needs an
  owner step after the merge stays open with that step written on it.
- Only pick up issues labeled for you, or unlabeled ones handed to you.
- Never sit waiting. When blocked, comment what it waits on (label
  `waiting on owner` only when the owner must act) and start the next issue.

## Autonomy
- Decide technical calls yourself (libraries, architecture, tooling,
  schema, tests): research current authoritative sources, decide, record the
  decision and sources on the issue and in `docs/DECISIONS.md`, proceed.
- Bring to the owner only: anything that costs real money, anything that
  touches users' data, production writes outside a deploy, and steps only
  they can do. Assign the issue, label it `waiting on owner`, write one
  comment with exactly what to do and the direct link, and move on.
- Run read-only production checks yourself. Never ask the owner to check
  something you can check.
- When the owner states a rule, write it into this file or the right doc in
  the same turn, with the date. Nothing lives only in a scratchpad or local
  memory.

## Secrets
- All secrets live in Google Secret Manager (project {{TODO}}). [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md#secrets)
  lists them and how to restore local copies.
- Never commit, print or paste a secret, and never keep the only copy in a
  file. Local copies (`.env*`, keys) are gitignored and agents do not read
  them.
- Agents use scoped cloud identities whose keys come from the secret store
  into the environment, never to disk.

## File organization
- Every file has one clear purpose and is named for what it is. No
  grab-bag files or modules (`util`, `utils`, `helpers`, `common`, `misc`).
- Folders group by feature, about 5 to 10 entries, no more than about 12.
  Tests sit next to the code; e2e specs group by user journey.
- About 600 lines per file is a soft limit; split along real seams. CI fails
  files over 1,000 lines (generated and vendored code excluded).
- Before adding, moving or splitting a file, follow the `code-organization`
  skill.

## Code rules
- Make invalid states unrepresentable at every layer: sum types per variant,
  optional only for real absence, an unspecified zero enum value, no
  sentinels or boolean combinations, CHECK constraints and foreign keys in
  the database. Parse input into these types once, at the boundary.
- One shape per layer: a table, one server struct, the wire message, one
  client model, one conversion at each boundary. Persisted or configured
  data uses a schema with stable field ids, not ad-hoc JSON.
- Prefer pure functions. Effects (I/O, database, network, UI, clocks) stay
  at the edges.
- Deliver what was asked. No unrequested refactors, no defensive code for
  cases that cannot happen, no helpers with one caller. If a test seems
  wrong, say so instead of changing it.
- Readable code; comments explain why in 1 to 3 sentences.
- No panics or unwraps outside tests; return an error. Never swallow an
  error with `|| true` or an empty catch.
- One user action is one request and one transaction.
- One identity per person; everything derived from "me" follows sign-in and
  sign-out without a reload.
- Anything that costs money per call goes through the rate limiter and quota.
- Every new RPC has authorization tests.
- API changes are additive; database changes follow expand and contract.
- No old-client compatibility code while in beta: raise the minimum client
  version instead, after the new build is live.
- No new dependency without saying why in the commit body.
- No em-dashes anywhere: copy, comments, docs, commit messages.

## Before you say "done"
Run only the checks relevant to the change: the typecheck, the unit tests
near what changed and one or two e2e specs that cover it. CI runs the rest;
fix forward if it goes red. How to run each kind of test is in
[docs/TESTING.md](docs/TESTING.md).
- Rust: `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` (use `-j8` on a shared machine).
- Proto: `buf lint`, `buf breaking --against '.git#branch=origin/main'`, `buf generate`; api-linter for new findings beyond its baseline.
- Tests never create accounts in production. A check that must run against
  production signs in as one dedicated test account it reuses.
- Every real input sample in the repo has a golden checked through the whole
  path (recorded input, server, wire, client conversion).
- When main goes red, the change that broke it is fixed first.
- State exactly what was verified and what was not. "Committed" is not
  "deployed".

## Merging and branches
- Work in your own worktree and branch. Merge your own PR once the local
  checks pass: rebase onto the latest `origin/main`, rerun the checks for
  every area touched, `gh pr merge --squash --delete-branch`. Do not wait for
  hosted CI.
- On a conflict, merge `origin/main` into the branch, fix it, rerun the
  checks. Never merge a PR that is not yours, never push to main directly.
- When everything is done the repo has 1 branch (`main`) and 0 open PRs. A
  branch with no PR for about 3 hours gets a PR or is deleted. Remove a
  worktree when its PR merges.

## Deploying
- Only the coordinator deploys, in batches (every few hours or when the
  owner asks), not on every push.
- Deploy the server before client code that depends on it, in the same run.
- After each deploy: check main's latest completed CI run, run the e2e
  suite, and verify reported fixes on the live system yourself before
  telling the owner.

## CI minutes
- Hosted runners cost money. CI runs on the self-hosted runner. Hosted
  runners only for jobs that cannot run there, by hand, never automatically.
- Docs-only changes run no CI. To skip CI for another change, end the commit
  message with the trailer `skip-checks: true` and run the checks locally.

## Commits
- Follow [CONTRIBUTING.md](CONTRIBUTING.md): imperative summary line, a body
  that says what and why, a handful of commits per logical change.
- Generated output, `.env*` and keys stay out of git.
