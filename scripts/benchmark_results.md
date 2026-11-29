# Benchmark results (recorded)

Linux 6.12.94+ x86_64, 4 cores, Intel(R) Xeon(R) Processor, 16387280 kB. Rust release binary built from this repository. These are the numbers the README Benchmarks table quotes. They are a record: the script that wrote them also ran a retired implementation and is gone.

Five runs of each command. The cell is median milliseconds, then min-max. Peak RSS is the highest VmHWM in kilobytes seen during those runs. Node was 22.23.4 and pytest was 9.2.0. itsdangerous is a depth-1 clone of pallets/itsdangerous; `freezegun` was installed so the suite could collect. Kill counts were the same on every run. Peak RSS below is for the Rust binary.

| Command | Rust ms | Rust peak RSS kB |
| --- | --- | --- |
| startup schema | 11 (11-11) | 1116 |
| generate JS sample | 11 (11-11) | 1104 |
| generate Python sample | 11 (11-11) | 1120 |
| run JS sample, no confirm | 743 (722-762) | 59748 |
| run Python sample, no confirm | 1130 (1090-1171) | 32272 |
| run Python sample, workers 4, no confirm | 491 (471-495) | 32220 |
| generate itsdangerous src | 21 (21-21) | 3620 |
| run itsdangerous, max 20 mutants, no confirm | 7003 (6995-7049) | 42552 |
