BEGIN { FS=OFS=","; print "wal,rows,warm,stage,victim,candidate_reached,candidate_check,baseline_reached,baseline_check,comparison" }
function get_key() { return $1 SUBSEP $2 SUBSEP $3 SUBSEP $4 SUBSEP $5 }
FNR==NR {
    if (FNR>1) baseline[get_key()]=$6 OFS $7
    next
}
FNR>1 {
    key=get_key()
    print $0,(key in baseline ? baseline[key] : "NA,NA"),
        (key in baseline && baseline[key]==$6 OFS $7 ? "SAME" : "DIFFERENT_OR_MISSING")
}
