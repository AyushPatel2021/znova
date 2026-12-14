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

The source is public, but znova is not open source. It is under the PolyForm Strict License 1.0.0 (see
`LICENSE`). You can read the code and run it for noncommercial purposes. You cannot distribute it, change
it, build new work from it, or use it commercially. If you want to do any of that, open an issue and ask.

## Contributing

The license does not allow changes, so pull requests are not accepted for now. Bug reports and ideas are
welcome as issues. Report security problems privately, see `SECURITY.md`.
