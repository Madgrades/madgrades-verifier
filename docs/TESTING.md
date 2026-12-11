# Testing

Everything runs locally and in CI against throwaway services. No test talks
to production's auth, database or paid APIs.

## Kinds of test

One row per kind this project has; delete the rest. When each runs:
local before done (only the relevant ones), CI on every PR, CI with the
`ci` label and on main, after deploy, or on a schedule.

| Kind | What it catches | Command | Runs |
| --- | --- | --- | --- |
| Unit and property | logic in pure functions | {{TODO}} | local, every PR |
| Database integration (real Postgres) | SQL, constraints, migrations up and down | {{TODO}} | local, `ci` label, main |
| API and handler (authz matrix per RPC) | authorization, conversions, transactions | {{TODO}} | local, `ci` label, main |
| Contract (`buf breaking`, parity fixtures) | breaking installed clients, two implementations disagreeing | {{TODO}} | every PR |
| External service goldens (recorded responses) | parsing real vendor output through the whole path | {{TODO}} | every PR |
| External service canary | vendor drift | {{TODO}} | weekly, after related deploys |
| Component screenshots | visual regressions, unrendered states | {{TODO}} | local for UI changes, `ci` label, main |
| End-to-end (journey tagged) | broken user journeys | {{TODO}} | touched specs locally; full suite on main and after deploy |
| Sync, offline, concurrency | races, multi-device, stale clients | {{TODO}} | local when touched, main |
| Production synthetic checks and uptime | real config, vendors, DNS, CORS | {{TODO}} | after deploy, scheduled |
| Performance budgets, fuzzing, coverage ratchet | slow paths, crashes on bad input, untested code | {{TODO}} | bundle size every PR; the rest scheduled or main |

## The hermetic stack

{{TODO: the one command, what it starts (database on tmpfs, auth emulator,
the server in test mode, fake paid backends), and how each checkout gets its
own ports.}}

- Each checkout runs its own stack on a slot hashed from its path. Never
  stop a stack you did not start.
- The server accepts emulator tokens only in test or development mode with
  a demo project.
- Test builds refuse production endpoints.

## Goldens

Every real input sample in the repo has a golden: the result a careful
person would produce, checked through the whole path (recorded external
response, server, wire, client conversion). A sample that does not match
yet is a known failure with its issue. Goldens run in CI on every change.
When anything that transforms input before an external system changes,
record again what that system actually receives.

{{TODO: where samples, recordings and goldens live; how to re-record.}}

## Journeys

Every e2e test names the user journey it protects, from one registry
({{TODO: path}}). A check fails on an untagged test or a journey with no
test.

## Flakes

Find the cause with repeat runs and wait on the real condition. No added
retries. A known broken spec is marked `fixme` with a reason and an issue.

## Production checks

Read-only, as one dedicated test account that is reused. Never create
accounts or data in production.

## CI

{{TODO: which jobs run on PRs by default, which need the `ci` label, how to
read a failed run (`gh run view <id> --log-failed`).}}
