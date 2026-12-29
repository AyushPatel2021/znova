# znova

An AI-native framework for business applications. Write a module (models, views, permissions, logic) as
typed files in a folder, put it on the module path, and the framework provides storage, API, UI, search,
history, migrations and AI access.

- Rust core, PostgreSQL, TypeScript modules, Vue Vapor client.
- Multi-tenant SaaS or a single self-hosted install.
- Built for coding agents to author modules correctly, and for end users to work with agents that act on
  records with their own permissions.

## Status: under development

znova is not finished and not ready for production. There are no releases yet. APIs, data formats and
module contracts change without notice, and the client is still to be built. The backend comes first.
Where the work is now and what comes next: `docs/status.md`.

## Where to start

Read `docs/decisions.md` and `docs/structure.md`. Working rules for contributors and agents: `CLAUDE.md`.

## License

znova is a commercial platform with an open developer kit (details: `LICENSING.md`).

- **Core** (everything without its own licence file): the znova Commercial License in `LICENSE`. The source
  is public to read. Evaluation, meaning non-production use with test data and building and testing modules,
  is allowed. Production use, redistribution and commercial deployment need a znova Cloud subscription or a
  self-hosted commercial license: open an issue to ask.
- **Developer SDK** (`packages/sdk`) and **module interfaces and example modules** (`spec`): Apache License
  2.0. Build modules with them and license or sell your modules however you like.
- Your business data and the modules you write yourself stay yours.
- Third-party material keeps its own licence (`DEPENDENCIES.md`, `NOTICE` files).

## Contributing

Pull requests are not accepted yet; a contributor agreement comes first. Bug reports and ideas are welcome
as issues. Report security problems privately, see `SECURITY.md`.
