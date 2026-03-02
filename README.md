# ShRust🦀

A lightweight, POSIX-compliant shell written entirely in Rust. 

## Features
* **Built-in commands:** `cd`, `pwd`, `echo`, `type`, `history`, `exit`.
* **External execution:** Runs any executable found in your system's `$PATH`.
* **Redirection:** Supports standard output (`>`), append (`>>`), standard error (`2>`), and error append (`2>>`).
* **Pipelining:** Chain commands together using `|` (e.g., `ls -l | grep txt`).
* **Auto-completion:** Tab-completion for builtins, external commands, and nested file paths.
* **History:** Persists command history to a file (`$HISTFILE`) and allows navigation/searching.

## Installation & Usage

Ensure you have [Rust and Cargo](https://rustup.rs/) installed.

```bash
# Clone the repository
git clone https://github.com/Mayan-101/shrust.git
cd shrust

# Build and run the shell
cargo run --release
