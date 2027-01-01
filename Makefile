# SPDX-License-Identifier: GPL-2.0-or-later

HOST_ARCH ?= $(shell uname -m)
WORKER_TARGET ?= $(HOST_ARCH)-unknown-linux-musl
WORKER_CC ?= musl-gcc
WORKER_TARGET_ENV := $(subst -,_,$(WORKER_TARGET))

PREFIX ?= /usr/local
BINDIR ?= $(PREFIX)/bin
LIBEXECDIR ?= $(PREFIX)/libexec
DATADIR ?= $(PREFIX)/share
DESTDIR ?=

CARGO ?= cargo
CARGO_FLAGS ?= --locked
DEVACP_LIBEXEC_DIR := $(LIBEXECDIR)/devacp

ifneq ($(shell command -v $(WORKER_CC) 2>/dev/null),)
WORKER_CC_ENV := CC_$(WORKER_TARGET_ENV)=$(WORKER_CC)
else
WORKER_CC_ENV :=
endif

.PHONY: all build release worker worker-release check test install clean

all: build

worker:
	$(WORKER_CC_ENV) $(CARGO) build -p devacp-mcp-worker --target $(WORKER_TARGET) $(CARGO_FLAGS)
	install -d target/debug
	install -m 0755 target/$(WORKER_TARGET)/debug/devacp-mcp-worker target/debug/devacp-mcp-worker

worker-release:
	$(WORKER_CC_ENV) $(CARGO) build --release -p devacp-mcp-worker --target $(WORKER_TARGET) $(CARGO_FLAGS)
	install -d target/release
	install -m 0755 target/$(WORKER_TARGET)/release/devacp-mcp-worker target/release/devacp-mcp-worker

build: worker
	DEVACP_LIBEXEC_DIR="$(DEVACP_LIBEXEC_DIR)" $(CARGO) build -p devacp -p devacp-provider-ollama $(CARGO_FLAGS)

release: worker-release
	DEVACP_LIBEXEC_DIR="$(DEVACP_LIBEXEC_DIR)" $(CARGO) build --release -p devacp -p devacp-provider-ollama $(CARGO_FLAGS)

check:
	python3 contrib/check-rules.py
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --workspace --all-targets $(CARGO_FLAGS) -- -D warnings

test: worker
	$(CARGO) test --workspace $(CARGO_FLAGS)

install: release
	install -d "$(DESTDIR)$(BINDIR)" "$(DESTDIR)$(DEVACP_LIBEXEC_DIR)" "$(DESTDIR)$(DATADIR)/devacp/agents" "$(DESTDIR)$(DATADIR)/devacp/sandboxes"
	install -m 0755 target/release/devacp "$(DESTDIR)$(BINDIR)/devacp"
	if [ -x target/release/devacp-provider-ollama ]; then \
		install -m 0755 target/release/devacp-provider-ollama "$(DESTDIR)$(BINDIR)/devacp-provider-ollama"; \
	fi
	install -m 0755 target/release/devacp-mcp-worker "$(DESTDIR)$(DEVACP_LIBEXEC_DIR)/devacp-mcp-worker"
	install -m 0644 config/devacprc config/theme.rc "$(DESTDIR)$(DATADIR)/devacp/"
	install -m 0644 config/agents/*.rc "$(DESTDIR)$(DATADIR)/devacp/agents/"
	install -m 0644 config/sandboxes/*.rc "$(DESTDIR)$(DATADIR)/devacp/sandboxes/"

clean:
	$(CARGO) clean
