# Deploying madgrades-verifier

## Environments

- Local: {{TODO}}
- Production: {{TODO: hosts, services, database}}

No staging until there are many users. Then it gets its own cloud project.

## Resources

| Resource | What | Managed by |
| --- | --- | --- |
| {{TODO}} | | OpenTofu (`infra/`) |

## Secrets

All secrets live in Google Secret Manager (project {{TODO}}). Never commit them, paste them into
chats or logs, or keep the only copy in a file.

| Secret | Becomes | Read by |
| --- | --- | --- |
| {{TODO}} | | |

Services get them at deploy time from the secret store. Local copies are
written by {{TODO: script}}, which never prints a value. A deploy fails when
a required secret is missing.

### Agent identities

{{TODO: the scoped identities agents use, what each may do, and the wrapper
script that loads its key into the environment.}}

## Deploying

Only the coordinator deploys, in batches.

{{TODO: the merge-and-deploy command and what it checks.}}

- Deploy the server before client code that depends on it.
- Migrations run before the new server takes traffic; expand and contract.
- After a deploy: check main's latest completed CI run, run the e2e suite
  locally, verify reported fixes on the live system.

## Rolling back

{{TODO}}

## Database backups

{{TODO: schedule, where they go, and the tested restore steps.}}

## Versions

{{TODO: what has a version (store app, web bundle, server), what it looks
like, when it changes, where it lives. For mobile apps with live updates:
the minimum native build per platform and when it rises.}}

## Monitoring and alerts

{{TODO: logs, error reporting, alerts (filed as GitHub issues), probes.}}
