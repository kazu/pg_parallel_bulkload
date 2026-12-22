# Validate the old and Rust probes against the same ordered client diagnostics.
{
    if (!match($0, /WARNING:[[:space:]]*/)) {
        if ($0 !~ /^[[:space:]]*$/) {
            print "unexpected stderr: " $0 > "/dev/stderr"
            bad = 1
        }
        next
    }
    message = substr($0, RSTART + RLENGTH)
    sequence = sprintf("%04d", count % 1000)
    expected = (count < 1000 ? "rejected one row " : "writer warning ") sequence
    if (message != expected) {
        print "WARNING " count ": " message " != " expected > "/dev/stderr"
        bad = 1
    }
    count++
}
END {
    if (count != 2000) {
        print "WARNING count: " count " != 2000" > "/dev/stderr"
        bad = 1
    }
    if (bad) exit 1
    print "verified " count " ordered WARNING messages"
}
