# Repository Guidelines

This guide is the first file in `flatcode`. The first implementation will establish the language, toolchain, and directory layout.

## Project Structure

Follow the chosen framework’s layout. If it leaves placement open, `src/` can hold source code, `tests/` can hold automated tests, and `assets/` can hold files loaded at runtime. Create directories as their first files are added. Describe the layout in the root `README.md` once it exists.

## Build, Test, and Development Commands

When adding the first runnable component, document the runtime version and the exact commands to install dependencies, run locally, build, and test as applicable. Verify those commands from a clean checkout. Include a sample invocation if running the component requires arguments or configuration.

## Coding Style and Naming

Use the language’s standard formatter for indentation and spacing. Follow its naming conventions for files, types, and functions. If you introduce a formatter or linter, document its check command alongside the build instructions.

## Testing Guidelines

Follow the test runner’s file naming convention so it can discover tests automatically. Name cases for observable behavior, such as `empty input returns an empty list`. For a bug fix, add a case that reproduces the original failure. Document how to run one test and the full suite, along with any coverage threshold the project adopts.

## Commits and Pull Requests

Once Git is initialized, use short imperative commit subjects such as `Add configuration loader`. In each pull request, explain the reason for the change and list the checks you ran. Link a related issue when one exists and include screenshots for visible interface changes.
