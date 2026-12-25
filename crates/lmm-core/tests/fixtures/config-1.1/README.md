A configuration directory as Local Model Manager 1.1.1 writes it, with paths and
keys replaced by placeholders. `config::tests::reads_and_keeps_a_1_1_config_dir`
checks that the current version reads it without issues and keeps every field
when it saves. `tools/smoke/upgrade.sh` does the same with a real 1.1.1 binary.
