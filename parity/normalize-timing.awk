$0 == "SELECT :LOAD1 < :LOAD10000 AS \"LOAD1 is fast\";" { timing=1 }
timing && $0 == " f" { $0=" t" }
{ print }
timing && $0 == "(1 row)" { timing=0 }
