#define _POSIX_C_SOURCE 200112L
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

/*
 * Rows of bench.packed (bench/schema.sql): seq, ts, key15, key14, key20,
 * n1, n2, n3, n4, s60, s192, s540.  seq runs from first_id; everything else
 * comes from mix(seq) with the fixed seed, so a row is a function of its
 * seq: the strings are lowercase hex at their full width, ts a second of
 * 2020, n1 any int4, n2 in 0..97, n3 in 0..1000, n4 in 0..100000.  The fixed
 * kind writes every column at a fixed width (FIXED_WIDTHS, 921 bytes a row);
 * convert turns that back into CSV.  The sample kind writes the four CSV
 * columns of the gate's tests (loader/tests/sample.sql, direct.sql) as
 * bench.sample had them: seq, ts, a 32-digit hex label and n2.
 */

static uint64_t mix(uint64_t x)
{
    x += UINT64_C(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)) * UINT64_C(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)) * UINT64_C(0x94d049bb133111eb);
    return x ^ (x >> 31);
}

/* n lowercase hex digits from the mix chain of seed, NUL-terminated */
static void hexn(char *out, int n, uint64_t seed)
{
    char word[17];
    int at = 0;
    while (at < n) {
        seed = mix(seed);
        snprintf(word, sizeof(word), "%016" PRIx64, seed);
        int take = n - at < 16 ? n - at : 16;
        memcpy(out + at, word, (size_t)take);
        at += take;
    }
    out[n] = '\0';
}

/* the fixed kind's column widths, in column order */
static const int FIXED_WIDTHS[12] = {20, 19, 15, 14, 20, 11, 10, 10, 10, 60, 192, 540};
#define FIXED_ROW 921

int main(int argc, char **argv)
{
    if (argc == 3 && !strcmp(argv[1], "evict")) {
        int fd = open(argv[2], O_RDWR);
        if (fd < 0)
            return 1;
        int failed = fsync(fd);
        if (!failed)
            failed = posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
        int close_failed = close(fd);
        return failed || close_failed;
    }
    if (argc == 3 && !strcmp(argv[1], "convert")) {
        FILE *input = fopen(argv[2], "rb");
        if (!input)
            return 1;
        char row[FIXED_ROW];
        size_t size;
        while ((size = fread(row, 1, sizeof(row), input))) {
            if (size != sizeof(row)) {
                fclose(input);
                return 1;
            }
            int at = 0;
            for (int c = 0; c < 12; ++c) {
                int w = FIXED_WIDTHS[c];
                if (printf("%s%.*s", c ? "," : "", w, row + at) < 0) {
                    fclose(input);
                    return 1;
                }
                at += w;
            }
            if (putchar('\n') == EOF) {
                fclose(input);
                return 1;
            }
        }
        int failed = ferror(input) || fflush(stdout) || ferror(stdout);
        return fclose(input) || failed;
    }
    if (argc != 4) {
        fprintf(stderr, "usage: generate csv|fixed|toast|duplicate|tbl|sample bytes first_id\n");
        return 2;
    }
    const char *kind = argv[1];
    if (strcmp(kind, "csv") && strcmp(kind, "fixed") &&
        strcmp(kind, "toast") && strcmp(kind, "duplicate") && strcmp(kind, "tbl") &&
        strcmp(kind, "sample"))
        return 2;
    uint64_t goal = strtoull(argv[2], NULL, 10);
    int64_t first = strtoll(argv[3], NULL, 10);
    uint64_t bytes = 0, rows = 0;
    setvbuf(stdout, NULL, _IOFBF, 1024 * 1024);
    while (bytes < goal) {
        int64_t seq = first + (int64_t)rows;
        if (!strcmp(kind, "duplicate") && rows && rows % 100 == 0)
            --seq;
        uint64_t value = mix((uint64_t)(first + (int64_t)rows) ^ UINT64_C(20261016));
        char key15[16], key14[15], key20[21], s60[61], s192[193], s540[541], stamp[20];
        hexn(key15, 15, value + 1);
        hexn(key14, 14, value + 2);
        hexn(key20, 20, value + 3);
        hexn(s60, 60, value + 4);
        hexn(s192, 192, value + 5);
        hexn(s540, 540, value + 6);
        int32_t n1 = (int32_t)(mix(value + 7) >> 32);
        unsigned n2 = (unsigned)(value % 97);
        unsigned n3 = (unsigned)(value % 1000);
        unsigned n4 = (unsigned)((value >> 8) % 100000);
        time_t epoch = 1577836800 + (time_t)(value % 31536000);
        strftime(stamp, sizeof(stamp), "%Y-%m-%d %H:%M:%S", gmtime(&epoch));
        int written;
        if (!strcmp(kind, "fixed"))
            written = printf("%20" PRId64 "%s%s%s%s%11" PRId32 "%10u%10u%10u%s%s%s",
                             seq, stamp, key15, key14, key20, n1, n2, n3, n4, s60, s192, s540);
        else if (!strcmp(kind, "tbl")) /* dbgen's .tbl: '|' after every field */
            written = printf("%" PRId64 "|%s|%s|%s|%s|%" PRId32 "|%u|%u|%u|%s|%s|%s|",
                             seq, stamp, key15, key14, key20, n1, n2, n3, n4, s60, s192, s540);
        else if (!strcmp(kind, "sample")) {
            char label[33];
            snprintf(label, sizeof(label), "%016" PRIx64 "%016" PRIx64, value, mix(value));
            written = printf("%" PRId64 ",%s,%s,%u", seq, stamp, label, n2);
        } else
            written = printf("%" PRId64 ",%s,%s,%s,%s,%" PRId32 ",%u,%u,%u,%s,%s,%s",
                             seq, stamp, key15, key14, key20, n1, n2, n3, n4, s60, s192, s540);
        if (written < 0)
            return 1;
        bytes += (unsigned)written;
        if (!strcmp(kind, "toast")) {
            for (int field = 0; field < 2; ++field) {
                if (fputs(field ? ",\\x" : ",", stdout) == EOF)
                    return 1;
                bytes += field ? 3 : 1;
                for (int j = 0; j < 512; ++j) {
                    written = printf("%016" PRIx64, mix(value + j + field * 512));
                    if (written < 0)
                        return 1;
                    bytes += (unsigned)written;
                }
            }
        }
        if (strcmp(kind, "fixed")) {
            if (putchar('\n') == EOF)
                return 1;
            ++bytes;
        }
        ++rows;
    }
    if (fflush(stdout) || ferror(stdout))
        return 1;
    fprintf(stderr, "rows=%" PRIu64 " bytes=%" PRIu64 " seed=20261016\n", rows, bytes);
    return 0;
}
