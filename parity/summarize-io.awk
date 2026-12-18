BEGIN { OFS=","; print "device,write_bytes" }
FNR==NR {
    for (i=2; i<=NF; i++) {
        split($i, field, "=")
        if (field[1]=="wbytes") before[$1]=field[2]
    }
    next
}
{
    for (i=2; i<=NF; i++) {
        split($i, field, "=")
        if (field[1]=="wbytes") print $1,field[2]-before[$1]
    }
}
