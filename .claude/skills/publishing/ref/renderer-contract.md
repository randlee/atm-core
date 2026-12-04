# Renderer Contract

- Direct agent template rendering uses the `sc-compose` CLI. Do not import
  `sc_compose` from an agent prompt or an inline Python command.
- Before a direct render, verify `sc-compose --version` is at least
  `SC_COMPOSE_MINIMUM_VERSION` in `.github/scripts/bootstrap_sc_compose.py`.
  Stop and report a sanitized version mismatch if it is below the minimum.
- Package Python code (`install.py`, integration examples, and tests) uses only
  the interpreter printed by `bootstrap_sc_compose.py`. That bootstrapper
  installs/upgrades the latest wheel and checks it meets
  `SC_COMPOSE_MINIMUM_VERSION`.
- Homebrew and Scoop channel workflows bootstrap that latest renderer on
  the runner via `.github/actions/setup-renderer`. They must not extract or
  execute the consumer product binary as a template renderer.
