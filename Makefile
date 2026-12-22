.DEFAULT_GOAL := all

PG_CONFIG ?= pg_config
CARGO ?= cargo
TARGET_DIR ?= target
DOCKER_PROJECT ?= ppbl
DOCKER_COMPOSE = docker compose

build_dir := $(abspath $(TARGET_DIR))
pg_config := $(or $(abspath $(shell command -v "$(PG_CONFIG)" 2>/dev/null)),$(PG_CONFIG))
dev_compose = $(DOCKER_COMPOSE) -p "$(DOCKER_PROJECT)" -f docker/parallel/compose.yaml
package_compose = $(DOCKER_COMPOSE) -p "$(DOCKER_PROJECT)-deb" -f docker/package/compose.yaml

.PHONY: all install check-pg docker-up docker-down deb ci __git_task_ci_probe

all: check-pg
	+PGRX_PG_CONFIG_PATH="$(pg_config)" \
		$(CARGO) build --release --locked -p ppbl -p ppbl-ring --target-dir "$(build_dir)"

install: check-pg
	@test -f "$(build_dir)/release/libppbl.so" && test -x "$(build_dir)/release/ppbl" \
		|| { echo 'Build ppbl with make before installing.' >&2; exit 1; }
	install -D -m 755 "$(build_dir)/release/libppbl.so" "$(DESTDIR)$$("$(pg_config)" --pkglibdir)/ppbl.so"
	install -D -m 755 "$(build_dir)/release/ppbl" "$(DESTDIR)$$("$(pg_config)" --bindir)/ppbl"
	install -D -m 644 loader/ppbl.control "$(DESTDIR)$$("$(pg_config)" --sharedir)/extension/ppbl.control"
	install -D -m 644 loader/ppbl--0.11.0.sql "$(DESTDIR)$$("$(pg_config)" --sharedir)/extension/ppbl--0.11.0.sql"

check-pg:
	@version=$$("$(pg_config)" --version) && \
		case "$$version" in "PostgreSQL 19."*) ;; \
		*) echo "Use PostgreSQL 19's pg_config via PG_CONFIG (found $$version)." >&2; exit 1;; esac

docker-up:
	$(dev_compose) build db
	$(dev_compose) up -d --wait db

docker-down:
	$(dev_compose) down

deb:
	$(package_compose) build package
	mkdir -p "$(build_dir)/deb"
	$(package_compose) run --rm -T package > "$(build_dir)/deb/packages.tar"
	tar -xf "$(build_dir)/deb/packages.tar" -C "$(build_dir)/deb"
	rm "$(build_dir)/deb/packages.tar"

__git_task_ci_probe: ; @true

ci:
	@CI_LOG="$(CI_LOG)" CI_MAX_FILE="$(CI_MAX_FILE)" BASE_REF="$(BASE_REF)" bash parity/ci.sh
