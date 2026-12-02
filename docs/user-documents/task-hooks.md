---
title: Task Hooks
audience: end-user
reviewed_for_release: 1.6.2
---

# Task Hooks

ATM task hooks are daemon-managed registrations for handling task commands.
Use `atm hook register --help`, `atm hook disable --help`, and
`atm hook list --help` for registration and lifecycle commands.

A task hook module can handle, pass through, decline, or refuse a task command.
For the module contract and examples, see [Hooks](./hooks.md).
