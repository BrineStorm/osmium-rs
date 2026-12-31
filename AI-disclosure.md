# AI Disclosure

## What this project contains

This is a port of osmium-tool and libosmium to Rust. It consists of **source code** for the library `osmium-oxide` and the program `osmium-rs`, plus **tests**, **maintenance scripts** and **documentation**. The program calls no AI model and ships no AI-generated data.

## AI tool usage by asset type

| Asset type | AI used | Contribution and scope | AI tools used |
|------------|---------|------------------------|---------------|
| Library and program code | Yes | Ported by AI from the C++ sources of osmium-tool 1.19.1 and libosmium 2.23.1. The compression comes from the C sources of zlib, bzip2 and LZ4. The developer set the scope and the rules | Claude Opus 5.6 |
| Tests and tools | Yes | The test driver, the small test files, the fuzzer and the scripts that compare the port with the original were written by AI | Claude Opus 5.6 |
| Code review | Yes | Separate AI agents reviewed the code every few commits and at each milestone, and the findings were fixed | Claude Fable 5.2, Claude Opus 5.6 |
| Documentation | Yes | The guides and code comments were written by AI | Claude Opus 5.6 |
| Tests of osmium-tool and licenses | No | The tests are downloaded from osmium-tool. The texts of the licenses and the copyright notices are copied | |

## How the result is checked

The port is checked against osmium-tool 1.19.1 itself. [README.md](README.md#how-the-port-is-checked) lists the checks, and [ARCHITECTURE.md](docs/ARCHITECTURE.md#checks) shows where they are.

Please report bugs in the [issues](https://github.com/BrineStorm/osmium-rs/issues).
