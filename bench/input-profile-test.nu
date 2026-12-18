use std/assert

def main [] {
    let dir = ($"tmp/input-profile-test-(random uuid)" | path expand)
    mkdir $dir
    let result_dir = ($dir | path join results 1073741824 new-2 repeat-1 minimal-indexes-direct-0-1)
    mkdir $result_dir
    'minimal,indexes,direct,0,1,ok,4,100,1073741824,0,0,0' | save -f ($result_dir | path join result.csv)
    let file = ($dir | path join db-1073741824-new-2-1.log)
    let rows = ([
        'PPBL_INPUT_PROFILE_EXPECT,2,5'
        'PPBL_INPUT_PROFILE,10,11,frame_records_write,2,2000000000,1000000000,10000000000,13000000000'
        'PPBL_INPUT_PROFILE,10,12,frame_records_write,3,3000000000,2000000000,10000000000,14000000000'
    ] | append ([initialization open frame0_count reader_reuse producer_slot_wait producer_publish consumer_input_wait consumer_release] | each {|stage|
        $"PPBL_INPUT_PROFILE,10,10,($stage),1,1000000000,500000000,10000000000,11000000000"
    }))
    $rows | str join (char nl) | save -f $file
    let good = (^nu bench/input-profile-summary.nu $dir | complete)
    assert equal $good.exit_code 0 $good.stderr
    let row = (open ($dir | path join input-profile-summary.csv) | where stage == frame_records_write | first)
    assert equal ($row.summed_wall_seconds | into float) 5.0
    assert equal ($row.cpu_seconds | into float) 3.0
    assert equal ($row.window_seconds | into float) 4.0
    assert equal ($row.active_thread_cpu_percent | into float) 60.0
    assert equal ($row.window_cpu_cores | into float) 0.75
    # A surviving initialization line must not hide missing producer logs.
    $rows | where {|line| $line !~ 'frame_records_write' } | str join (char nl) | save -f $file
    assert not equal (^nu bench/input-profile-summary.nu $dir | complete).exit_code 0
    # Missing frames and missing worker identities are independently rejected.
    $rows | str join (char nl) | str replace ',2,5' ',2,6' | save -f $file
    assert not equal (^nu bench/input-profile-summary.nu $dir | complete).exit_code 0
    $rows | str join (char nl) | str replace ',10,12,' ',10,11,' | save -f $file
    assert not equal (^nu bench/input-profile-summary.nu $dir | complete).exit_code 0
    $rows | str join (char nl) | save -f $file
    'minimal,indexes,direct,0,1,failed,4,100,1073741824,0,0,0' | save -f ($result_dir | path join result.csv)
    assert not equal (^nu bench/input-profile-summary.nu $dir | complete).exit_code 0
    rm $file
    let old_dir = ($dir | path join results 1073741824 old-2 repeat-1 minimal-indexes-direct-0-1)
    mkdir $old_dir
    'minimal,indexes,direct,0,1,ok,4,100,1073741824,0,0,0' | save -f ($old_dir | path join result.csv)
    let old_file = ($dir | path join db-1073741824-old-2-1.log)
    let old_rows = ([
        'PPBL_INPUT_PROFILE_EXPECT,2,5'
        'PPBL_INPUT_PROFILE,10,10,frame_read_decode,100,1000000000,500000000,10000000000,11000000000'
        'PPBL_INPUT_PROFILE,11,11,frame_read_decode,2,1000000000,500000000,10000000000,11000000000'
        'PPBL_INPUT_PROFILE,12,12,frame_read_decode,3,1000000000,500000000,10000000000,11000000000'
    ] | append ([initialization open frame0_count compressed_read decode] | each {|stage|
        $"PPBL_INPUT_PROFILE,10,10,($stage),1,1000000000,500000000,10000000000,11000000000"
    }))
    $old_rows | str join (char nl) | save -f $old_file
    assert equal (^nu bench/input-profile-summary.nu $dir | complete).exit_code 0
    # Parent reads must not conceal a missing old input worker.
    $old_rows | where {|line| $line !~ ',12,12,' } | str join (char nl) | save -f $old_file
    assert not equal (^nu bench/input-profile-summary.nu $dir | complete).exit_code 0
    rm -r $dir
    print 'input-profile summary: overlap, missing stage/frame/worker, failed case, old parent exclusion passed'
}
