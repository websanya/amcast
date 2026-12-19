.PHONY: fmt lint test js-check check

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

js-check:
	node --check js/musickit_runtime.js
	! grep -rn "innerHTML" js/

check: lint test js-check
