# Queries

The highlights and injections queries come from [mitos](https://github.com/mitos-editor/mitos), a fork of Helix,
at revision `05d58be430caab728d0384b46a489cf38dd04a40`. The inherited query directories come from the same revision.
The queries of Dockerfile, Git attributes, Git ignore, Groovy, Mermaid, Protobuf, SCSS, Starlark and XML come from their
grammar repositories at the revisions below. Jujuba provides the Go checksum query and injects YAML in Helm manifests.
Go templates can contain any text, so their queries highlight the template actions and leave the surrounding text plain.

The locals queries are left out, because they take a fifth of the time of a parse and only change the kind of a few
variables. Without them, the patterns of the JavaScript and TypeScript queries that skip local variables
(`#is-not? local`) match those too.

Update each grammar and its queries in the same commit. Record the revisions here and in the workspace's
`Cargo.toml`. Keep the Go documentation-comment patterns limited to the comment next to a declaration, since matching
the whole run of comments can exhaust the parse deadline. Keep the Helm YAML injections and the Go checksum query
when updating the Mitos queries.

## Licenses

The queries from Mitos are licensed under the Mozilla Public License 2.0:

> This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not
> distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

`markdown/injections.scm` and `markdown.inline/highlights.scm` say that they come from nvim-treesitter, whose queries
are licensed under the Apache License 2.0, but name no license themselves. A part of `yaml/injections.scm` comes from
nvim-treesitter too, under the Apache License 2.0, as the file says.

The queries from grammar repositories use the MIT license. Their copyright notices are in
[LICENSE-MIT](LICENSE-MIT).

## Grammar versions

Queries compile against the node types and fields of a specific grammar revision. The table lists the grammar
revision matched by each set of queries. For git dependencies, the workspace manifest records the full revision.

| Queries                       | Grammar repository                              | Revision  | Dependency                                |
| ----------------------------- | ----------------------------------------------- | --------- | ----------------------------------------- |
| `bash`                        | `tree-sitter/tree-sitter-bash`                  | `a06c2e4` | `tree-sitter-bash` 0.25.1                 |
| `batch`                       | `wharflab/tree-sitter-batch`                    | `2aa22f0` | git                                       |
| `c`                           | `tree-sitter/tree-sitter-c`                     | `b780e47` | `tree-sitter-c` 0.24.2                    |
| `cpp`                         | `tree-sitter/tree-sitter-cpp`                   | `c009222` | git                                       |
| `css`                         | `tree-sitter/tree-sitter-css`                   | `dda5cfc` | `tree-sitter-css` 0.25.0                  |
| `diff`                        | `the-mikedavis/tree-sitter-diff`                | `ada384a` | git                                       |
| `dockerfile`                  | `wharflab/tree-sitter-containerfile`            | `1df9124` | `tree-sitter-containerfile` 0.9.2         |
| `git-attributes`              | `tree-sitter-grammars/tree-sitter-gitattributes` | `8aa2846` | git                                       |
| `git-ignore`                  | `konomanoasa/tree-sitter-gitignore`             | `8c34031` | `konomanoasa-tree-sitter-gitignore` 0.8.0 |
| `go`                          | `tree-sitter/tree-sitter-go`                    | `2346a3a` | git                                       |
| `gomod`                       | `camdencheek/tree-sitter-go-mod`                | `2e88687` | git                                       |
| `gosum`                       | `tree-sitter-grammars/tree-sitter-go-sum`       | `27816eb` | git                                       |
| `gotmpl`, `helm`              | `neoden/tree-sitter-go-template`                | `f52e624` | git                                       |
| `gowork`                      | `M0X-Labs/tree-sitter-go-work`                  | `acb0617` | git                                       |
| `groovy`                      | `dekobon/tree-sitter-groovy`                    | `fc6c8f5` | `dekobon-tree-sitter-groovy` 0.7.0        |
| `hcl`                         | `tree-sitter-grammars/tree-sitter-hcl`          | `64ad627` | git                                       |
| `html`                        | `tree-sitter/tree-sitter-html`                  | `73a3947` | git                                       |
| `ini`                         | `justinmk/tree-sitter-ini`                      | `e4018b5` | git                                       |
| `java`                        | `tree-sitter/tree-sitter-java`                  | `e10607b` | git                                       |
| `javascript`, `jsx`           | `tree-sitter/tree-sitter-javascript`            | `58404d8` | `tree-sitter-javascript` 0.25.0           |
| `jinja`                       | `uros-5/tree-sitter-jinja2`                     | `7e489cd` | `tree-sitter-jinja2` 0.0.16               |
| `jjrevset`                    | `bryceberger/tree-sitter-jjrevset`              | `d9af239` | git                                       |
| `json`                        | `tree-sitter/tree-sitter-json`                  | `254c42a` | git                                       |
| `json5`                       | `grammar-orchard/tree-sitter-json5-orchard`     | `adf634d` | `tree-sitter-json5-orchard` 0.1.1           |
| `kotlin`                      | `fwcd/tree-sitter-kotlin`                       | `d6af96d` | git                                       |
| `make`                        | `tree-sitter-grammars/tree-sitter-make`         | `5e9e8f8` | `tree-sitter-make` 1.1.1                  |
| `markdown`, `markdown.inline` | `tree-sitter-grammars/tree-sitter-markdown`     | `41ff24a` | `tree-sitter-md` 0.5.4                    |
| `mermaid`                     | `Latias94/merman`                              | `e61c3f4` | `tree-sitter-mermaid` 0.3.6                 |
| `nix`                         | `numtide/tree-sitter-nix`                       | `381ec8d` | git                                       |
| `pip-requirements`            | `tree-sitter-grammars/tree-sitter-requirements` | `2c3bb29` | `tree-sitter-requirements` 0.6.1          |
| `powershell`                  | `airbus-cert/tree-sitter-powershell`            | `65ea691` | `tree-sitter-powershell` 0.26.6           |
| `properties`                  | `tree-sitter-grammars/tree-sitter-properties`   | `6310671` | git                                       |
| `protobuf`                    | `coder3101/tree-sitter-proto`                   | `68a898a` | `tree-sitter-proto` 0.6.1                 |
| `python`                      | `tree-sitter/tree-sitter-python`                | `26855ea` | git                                       |
| `ruby`                        | `tree-sitter/tree-sitter-ruby`                  | `ad907a6` | git                                       |
| `rust`                        | `tree-sitter/tree-sitter-rust`                  | `77a3747` | `tree-sitter-rust` 0.24.2                 |
| `scss`                        | `alfpricot/tree-sitter-scss-modern`             | `66db8c3` | `tree-sitter-scss-modern` 0.3.3           |
| `sql`                         | `derekstride/tree-sitter-sql`                   | `4cd7224` | `tree-sitter-sequel` 0.3.13               |
| `starlark`                    | `tree-sitter-grammars/tree-sitter-starlark`     | `a453dbf` | `tree-sitter-starlark` 1.3.0              |
| `toml`                        | `tree-sitter-grammars/tree-sitter-toml`         | `64b5683` | `tree-sitter-toml-ng` 0.7.0               |
| `typescript`, `tsx`           | `tree-sitter/tree-sitter-typescript`            | `75b3874` | `tree-sitter-typescript` 0.23.2           |
| `xml`                         | `tree-sitter-grammars/tree-sitter-xml`          | `4b64dd3` | `tree-sitter-xml` 0.7.0                   |
| `yaml`                        | `tree-sitter-grammars/tree-sitter-yaml`         | `a1c4812` | git                                       |

The JavaScript, Rust and TypeScript release tarballs have the same parser, scanner and node types as the revisions
above. The maintained YAML fork has the node types used by the original grammar's Mitos queries.

The Go template and Go workspace forks expose their parsers through `tree-sitter-language`, so Jujuba can use
them with the same Tree-sitter runtime as the other grammars.
