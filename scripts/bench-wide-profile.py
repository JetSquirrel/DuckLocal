"""Compare two DuckLocal builds using identical native-table and CSV profile fixtures."""
import argparse
import json
import statistics
import subprocess
import tempfile
from pathlib import Path


def invoke(binary, *args):
    run = subprocess.run([binary, *args], check=True, capture_output=True)
    return json.loads(run.stdout)


def fixture(binary, root):
    db = root / "wide.duckdb"
    csv = root / "wide.csv"
    create = Path(__file__).with_suffix(".sql").read_text(encoding="utf-8")
    export = "COPY (SELECT * FROM wide LIMIT 20000) TO '{}' (HEADER)".format(
        str(csv).replace("'", "''")
    )
    for sql in [create, export]:
        invoke(binary, "query", "--database", db, "--read-write", "--sql", sql)
    return {
        "native": ["schema", "--database", db, "--table", "wide", "--stats"],
        "csv": ["schema", csv, "--stats"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--runs", type=int, default=9)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    binaries = [args.base.resolve(), args.candidate.resolve()]
    with tempfile.TemporaryDirectory() as directory:
        for name, command in fixture(binaries[0], Path(directory)).items():
            samples = [[], []]
            expected = None
            for trial in range(args.runs + 1):
                for index in ([0, 1] if trial % 2 == 0 else [1, 0]):
                    result = invoke(binaries[index], *command)
                    elapsed = result.pop("elapsed_ms")
                    if expected is None:
                        expected = result
                    elif result != expected:
                        raise ValueError(f"{name}: profile output changed")
                    if trial:
                        samples[index].append(elapsed)
            print(json.dumps({
                "fixture": name,
                "base_ms": samples[0],
                "candidate_ms": samples[1],
                "medians_ms": [statistics.median(times) for times in samples],
            }), flush=True)


if __name__ == "__main__":
    main()
