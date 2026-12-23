## Not yet released

trusty-assistants (binary `ta`) is in development in this repository. It has
no release: it is not on crates.io, it has no public install, and the
trusty-tools installer does not include it. This page describes the work as
the repository states it today. Commands and behavior can change before the
first release.

## An assistant core, not a harness

trusty-assistants is the assistant core of the trusty-* tools. Each assistant
instance has its own home directory, `~/trusty-agents/<id>/`, which holds its
`instructions.md` and its stores. The crate covers channels and listeners,
memory and knowledge, and one serving surface, a stdio MCP server.

It has no agent harness. Coding work belongs to trusty-code, and multi-project
orchestration belongs to trusty-mpm. `ta` opens no network listener.

## Commands in development

- `ta list` lists the instances `ta ask` accepts.
- `ta ask <instance> <question…>` asks an instance and prints the answer on
  stdout and nothing else, so a script can capture it.
- `ta handoff <instance> --to tm|tc [--key <key>] [--] <task…>` hands a task
  to trusty-mpm or trusty-code. With `--key`, the same task sent twice runs
  once.
- `ta config <verb>` manages inference provider credentials.
- `ta mcp-serve` serves `chat` and `dispatch_task` as a stdio MCP server.

`ta` does not create instances. An instance is a directory holding
`instructions.md`, and the model call needs an inference provider key.

## Where to follow it

The [trusty-assistants documentation](/docs/tools/trusty-assistants) and the
crate's source track the work. This page will carry install steps once a
release ships.
