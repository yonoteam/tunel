.PHONY: check check-everything check-affected test-check asr-unit

check:
	@./scripts/run.sh

check-everything:
	./scripts/run.sh --everything

check-affected:
	./scripts/run.sh --affected $(BASE)

test-check:
	bash scripts/test-check.sh

asr-unit:
	XDG_CACHE_HOME="$(CURDIR)/tmp/mamba-cache" micromamba run -n tunel python -m unittest discover -s asr/tests -t asr -v
	bash scripts/test-install-asr.sh
