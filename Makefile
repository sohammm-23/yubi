# Developer entry points. `make run` is the one-command build-and-run path.
# Recipes use tabs.

.PHONY: run test lint bench redteam replay demo demo-time

run:
	docker build -t mm-agent . && \
	if [ -t 1 ]; then docker run --rm -t mm-agent demo; else docker run --rm mm-agent demo; fi

test:
	cargo test --workspace --locked

lint:
	cargo fmt --check && cargo clippy --workspace --all-targets --locked -- -D warnings

bench:
	cargo run --release --locked -p mm-cli -- bench --seeds 50

redteam:
	cargo run --release --locked -p mm-cli -- redteam

replay:
	cargo run --release --locked -p mm-cli -- replay

demo:
	cargo run --release --locked -p mm-cli -- demo

# Cold build and demo run timed separately. `date +%s` works on macOS and Linux.
# Both times are printed even if the demo exits non-zero.
demo-time:
	@start=$$(date +%s); \
	docker build --no-cache -t mm-agent .; build_rc=$$?; \
	mid=$$(date +%s); \
	run_rc=0; \
	if [ $$build_rc -eq 0 ]; then docker run --rm mm-agent demo; run_rc=$$?; fi; \
	end=$$(date +%s); \
	printf 'cold docker build: %ss\n' "$$((mid - start))"; \
	[ $$build_rc -ne 0 ] || printf 'docker run (mm demo): %ss\n' "$$((end - mid))"; \
	[ $$build_rc -eq 0 ] && [ $$run_rc -eq 0 ]
