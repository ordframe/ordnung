"""Run from the repository root after cargo build --release."""

from statistics import median
from subprocess import run
from time import perf_counter


def patch(extension, statement):
    return (
        f"diff --git a/test.{extension} b/test.{extension}\n"
        f"--- a/test.{extension}\n+++ b/test.{extension}\n"
        "@@ -0,0 +1,2500 @@\n"
        + "".join(f"+{statement.format(i)}\n" for i in range(2500))
    )


data = "".join(
    patch(ext, stmt)
    for ext, stmt in [
        ("ts", "const value{}: number = getValue();"),
        ("js", "const item{} = await getItem();"),
        ("rs", "let value_{} = load()?;"),
        ("php", "$item{} = getItem();"),
    ]
).encode()


def measure():
    start = perf_counter()
    result = run(
        ["target/release/ordnung", "check", "--diff", "-", "--format", "json"],
        input=data,
        capture_output=True,
        check=True,
    )
    assert result.stdout.strip() == b"[]", result.stdout[:200]
    return (perf_counter() - start) * 1000


measure()
print(f"10.000 Zeilen, 4 Dateien, lokal, inkl. Prozessstart: {median(measure() for _ in range(11)):.1f} ms (Median)")
