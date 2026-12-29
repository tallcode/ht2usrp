BIN = $(DESTDIR)/usr/local/bin
DOC = $(DESTDIR)/usr/local/share/doc/ht2usrp
UNIT = $(DESTDIR)/etc/systemd/system
# Keep the path identical across an ordinary build and a sudo install, even
# when Cargo has a user-specific target-dir setting.
TARGET_DIR ?= target
BINARY ?= $(TARGET_DIR)/release/ht2usrp
DIST_DIR ?= dist
DOCS = LICENSE README.md CONFIGURATION.md PROTOCOL.md simplex.toml duplex.toml vr-n7600.toml vr-n7600-duplex.toml

.PHONY: build fmt lint test check install dist dist-x64 dist-arm64
build:
	cargo build --release --locked --target-dir "$(TARGET_DIR)"

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets --all-features -- -D warnings

test:
	cargo test --locked

check: lint test

# Build as the regular user. Replace the previous symlink without following it.
install:
	test -x "$(BINARY)" || { echo "Run make build first"; exit 1; }
	install -d "$(BIN)" "$(DOC)" "$(UNIT)"
	install -m 0755 "$(BINARY)" "$(BIN)/ht2usrp.new"
	mv -f "$(BIN)/ht2usrp.new" "$(BIN)/ht2usrp"
	install -m 0644 $(DOCS) "$(DOC)/"
	install -m 0644 ht2usrp.service "$(UNIT)/"

dist:
	mkdir -p "$(DIST_DIR)"
	COPYFILE_DISABLE=1 tar -czf "$(DIST_DIR)/ht2usrp.tar.gz" Cargo.toml Cargo.lock src tests \
		Makefile ht2usrp.service $(DOCS)

dist-x64: RUST_TARGET = x86_64-unknown-linux-gnu
dist-arm64: RUST_TARGET = aarch64-unknown-linux-gnu
dist-x64 dist-arm64:
	cargo build --release --locked --target-dir "$(TARGET_DIR)" --target $(RUST_TARGET)
	mkdir -p "$(DIST_DIR)"
	COPYFILE_DISABLE=1 tar -czf "$(DIST_DIR)/ht2usrp-linux-$(patsubst dist-%,%,$@).tar.gz" Makefile ht2usrp.service $(DOCS) \
		-C "$(TARGET_DIR)/$(RUST_TARGET)/release" ht2usrp
