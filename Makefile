# The default target builds the four applications and their native launcher without changing the desktop.
.DEFAULT_GOAL := build
.PHONY: all build check test verify smoke live workflows prepare install uninstall run archive
all: build
build check test verify smoke live workflows prepare install uninstall:
	@./scripts/dev.sh $@
run:
	@./scripts/dev.sh run
archive:
	@./scripts/dev.sh archive $(if $(OUTPUT),"$(OUTPUT)")
