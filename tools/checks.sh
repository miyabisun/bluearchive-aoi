#!/bin/sh
# Every check a commit has to pass before it is pushed, in one place:
# the pre-push hook (.githooks/pre-push) runs this script.
#   sh tools/checks.sh        from the repository's root
cargo fmt --check || exit 1
cargo clippy --all-targets --locked -- -D warnings || exit 1
cargo test --locked || exit 1
