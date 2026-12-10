# Repository Licensing

This repository contains the Nia compiler implementation, the standard library
and runtime, project documentation, and repository metadata. These materials do not all share the
same license.

## Compiler Implementation

The `nia` compiler implementation is licensed under `GPL-3.0-or-later`.

This covers:

- `crates/`
- `Cargo.toml`
- `Cargo.lock`
- compiler-oriented test sources and fixtures in this repository

The full GPLv3 text is available at
[LICENSES/GPL-3.0-or-later.txt](LICENSES/GPL-3.0-or-later.txt).

The `or-later` grant means the covered compiler implementation may be used
under the terms of the GNU General Public License version 3, or any later
version published by the Free Software Foundation.

## Standard Library and Runtime

The sources under `lib/`, the standard library, the runtime, and the import
descriptions the toolchain ships, are licensed under the MIT license. They are
compiled into the programs that use them, so they carry the most permissive
common license: a program may be distributed under any terms, open or closed,
as long as it keeps the MIT notice for these sources.

The MIT text is in [lib/LICENSE](lib/LICENSE), which every toolchain
distribution ships with the library, and in
[LICENSES/MIT.txt](LICENSES/MIT.txt).

## Documentation

The documentation in `README.md` and `docs/` is not licensed under the compiler
implementation license unless a future document explicitly says otherwise.

This keeps the language specification and project notes separate from the
compiler's copyleft terms. A dedicated documentation license can be chosen later
without changing the compiler license.

## User Programs and Future Projects

Nia programs compiled with `nia` are not covered by the compiler license merely
because they were compiled with `nia`.

Nia ecosystem repositories, such as libraries and tools, are separate projects
and declare their own licenses.
