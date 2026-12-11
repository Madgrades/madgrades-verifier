# madgrades-verifier architecture

How the system is put together. Written for an engineer who has not read
the code. Keep it current: a new top-level folder, layer or boundary is
added here in the same PR.

## Repo map

| Path | What it is |
| --- | --- |
| {{TODO}} | |

## System diagram

```mermaid
flowchart LR
  Client["{{TODO: client}}"] -- "{{TODO: protocol}}" --> Server["{{TODO: server}}"]
  Server --> DB[("Postgres")]
```

## Layers

{{TODO: the layers on each side and the dependency rule (imports point down only).}}

## Data model

{{TODO: tables, what is relational and what is a document, and why.}}

## Representations

Each thing has one shape per layer and one conversion per boundary.

| Shape | Where | Converted by |
| --- | --- | --- |
| {{TODO}} | | |

## Shared mechanisms

The one module for each concern. Code that needs the concern goes through it.

| Concern | Module |
| --- | --- |
| API client | {{TODO}} |
| Errors shown to users | {{TODO}} |
| {{TODO}} | |

## Identity and access

{{TODO: where "me" comes from, how each RPC authorizes.}}

## Constraints to know before changing things

{{TODO: invariants a reader cannot see in the code.}}
