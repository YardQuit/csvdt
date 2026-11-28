"""What a run costs in memory, against what KNOWN LIMITS promises.

Two claims, and they are of different kinds, and a third that follows from
the first. That memory grows with the
widest record and not with the file is a property of the design: break it
and a large file stops working on a small machine, quietly, in the field.
That one enormous field costs about twice its own size is a measured figure,
and figures drift.

So the first is held tightly and the second loosely. A run over a million
rows must not cost meaningfully more than a run over a thousand: that is the
regression worth catching, and it is the same answer on any machine. The
multiplier is allowed a wide band, because it depends on an allocator and a
page size, and a check that fails on somebody's laptop for being right is
worse than no check.

The third is the first again for what is not a record. Lines the reader
passes over on its way to the next record, blank lines, comment lines and
the lines inside one quoted field, are counted so a record can be given its
line, and the count must not keep anything for each of them.

A large field is measured on the first line as well as the second. The CSV
reader keeps the first record as the header it may be asked for, and kept
two copies of it, so a field there cost three times what one anywhere else
did, until the run gave it a header of its own.

Fixtures are written to disk rather than held here and piped in. Measuring a
child's peak by fork and wait4 while the parent holds the fixture in memory
reports the parent's pages, inherited across the fork: that read 99 MiB for
an 88 MB file where the kernel's own high-water mark for the run was 5 MiB,
and made a flat curve look linear.
"""
import os, subprocess, sys, tempfile

import harness

MIB = 1 << 20


def peak_kib(args, path):
    """The child's high-water mark, in KiB, for one run over PATH.

    Taken from RUSAGE_CHILDREN, which only ever rises within a process, so
    each measurement is made in a subprocess of its own and read back.
    """
    reader = (
        "import os,resource,subprocess,sys\n"
        "with open(os.devnull,'wb') as n:\n"
        "    done = subprocess.run(sys.argv[1:], stdout=n, stderr=subprocess.PIPE)\n"
        "print(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)\n"
        "print(done.returncode)\n"
        "sys.stdout.flush()\n"
        "sys.stdout.buffer.write(done.stderr[:300])\n"
    )
    out = subprocess.run([sys.executable, "-c", reader, harness.CSVDT] + args + [path],
                         capture_output=True, timeout=300)
    try:
        kib, status, said = out.stdout.decode().split("\n", 2)
        kib, status = int(kib), int(status)
    except ValueError:
        return None
    if harness.crashed(subprocess.CompletedProcess([], status, b"", said.encode())):
        print(f"csvdt crashed (exit {status}) measuring {' '.join(args)}\n"
              f"  {said.strip()}", file=sys.stderr)
        sys.exit(1)
    return kib


def rows_file(directory, n):
    row = b"2024-06-15T14:00:00Z,x\n"
    block = 10000
    return harness.written(directory, f"rows-{n}.csv", b"a,b\n",
                           *[row * block] * (n // block),
                           row * (n % block))


def field_file(directory, mb, first=False):
    """A file holding one field of MB megabytes, on the second line, or on
    the first where FIRST is set, where a header would be."""
    if first:
        return harness.written(directory, f"first-field-{mb}.csv", b'"',
                               *[b"z" * MIB] * mb, b'",b\n1,2\n')
    return harness.written(directory, f"field-{mb}.csv", b'a,b\n"',
                           *[b"z" * MIB] * mb, b'",1\n')


def passed_lines_file(directory, kind, n):
    """A record, N lines of KIND for the reader to pass over, and a record."""
    line = {"blank": b"\n", "comment": b"# c\n", "quoted": b"x\n"}[kind]
    opened, closed = (b'"', b'"') if kind == "quoted" else (b"", b"")
    block = 100_000
    return harness.written(directory, f"{kind}-{n}.csv", b"a\n", opened,
                           *[line * block] * (n // block), closed, b"\nb\n")


def main():
    findings = []
    if not sys.platform.startswith("linux"):
        print("memory: skipped, ru_maxrss is not in KiB off Linux")
        return 0

    with tempfile.TemporaryDirectory() as directory:
        # 1. Memory must not grow with the file. A thousand rows and a
        # million of the same row differ by 23 MB of input; the run should
        # not differ by anything like it.
        small = peak_kib(["-H", "-p"], rows_file(directory, 1_000))
        large = peak_kib(["-H", "-p"], rows_file(directory, 1_000_000))
        if small is None or large is None:
            print("memory: could not measure, skipped")
            return 0
        grew = (large - small) / 1024.0
        # A generous ceiling: anything under a few MiB is buffers and noise,
        # while a run that held the file would be up by 20 MiB and more.
        if grew > 8:
            findings.append(
                ("MEMORY GROWS WITH THE FILE",
                 f"1k rows {small/1024:.1f} MiB, 1M rows {large/1024:.1f} MiB, "
                 f"up {grew:.1f} MiB over 23 MB of extra input"))

        # 2. One enormous field costs about twice its own size. Measured at
        # two sizes so the baseline falls out of the difference rather than
        # having to be guessed at.
        # The first line too, as a header and as data: the reader there
        # keeps copies of its own unless it is kept from them.
        for where, args, first in (("on the second line", ["-H", "-p"], False),
                                   ("in the header", ["-H", "-p"], True),
                                   ("on the first line", [], True)):
            eight = peak_kib(args, field_file(directory, 8, first))
            thirty_two = peak_kib(args, field_file(directory, 32, first))
            if eight is not None and thirty_two is not None:
                marginal = (thirty_two - eight) / 1024.0 / 24.0
                if not 1.2 <= marginal <= 3.5:
                    findings.append(
                        ("A LARGE FIELD COSTS A DIFFERENT MULTIPLE",
                         f"{where}, {marginal:.2f}x the field, and the help "
                         f"says about twice; 8 MB {eight/1024:.1f} MiB, "
                         f"32 MB {thirty_two/1024:.1f} MiB"))

        # 3. Lines passed over keep nothing each. Three million more of
        # them cost 48 MB and more if they did; buffers are a few MiB.
        for kind, args in (("blank", []), ("comment", ["--comment", "#"]),
                           ("quoted", [])):
            small = peak_kib(args, passed_lines_file(directory, kind, 1_000_000))
            large = peak_kib(args, passed_lines_file(directory, kind, 4_000_000))
            if small is not None and large is not None and (large - small) / 1024.0 > 8:
                findings.append(
                    ("MEMORY GROWS WITH THE LINES PASSED OVER",
                     f"1M {kind} lines {small/1024:.1f} MiB, 4M "
                     f"{large/1024:.1f} MiB"))

    print(f"memory: {len(findings)} findings")
    for kind, detail in findings:
        print(f"  [{kind}]")
        print(f"      {detail}")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
