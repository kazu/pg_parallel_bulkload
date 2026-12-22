#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_buffered_writer(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::buffered_writer(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_buffered_writer);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_direct_writer(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::direct_writer(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_direct_writer);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_direct_writer_empty(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::direct_writer_empty(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_direct_writer_empty);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_buffered_writer_empty(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::buffered_writer_empty(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_buffered_writer_empty);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_loadstatus_bytes(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::loadstatus_bytes(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_loadstatus_bytes);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_writer_verify_target(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::verify_target(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_writer_verify_target);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_writer_truncate_table(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::truncate_table(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_writer_truncate_table);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_writer_param(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::writer::writer_param(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_writer_param);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_legacy_binary_sink(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::binary_sink::binary_writer(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_legacy_binary_sink);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_parallel_buffered_writer(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::queue::parallel_buffered_writer(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_parallel_buffered_writer);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_binary_col(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::reader::binary_col(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_binary_col);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_reader_settings(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::reader::reader_settings(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_reader_settings);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_binary_record(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::reader::binary_record(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_binary_record);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_convert_former_value(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::convert::former_value(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_convert_former_value);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_convert_checker_constraints(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::convert::checker_constraints(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_convert_checker_constraints);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_convert_filter_tuple(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::convert::filter_tuple(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_convert_filter_tuple);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_convert_tupledesc_match(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::convert::tupledesc_match(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_convert_tupledesc_match);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_convert_filter_init_acl(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::convert::filter_init_acl(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_convert_filter_init_acl);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_function_parser(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::function_parser::function_parser(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_function_parser);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_file_source(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::source::file_source(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_file_source);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_csv_reader(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::source::csv_reader(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_csv_reader);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn probe_tuple_to_cstring(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::tuple::tuple_to_cstring(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_probe_tuple_to_cstring);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_logger(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::logger::unit_logger(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_logger);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_logger_concurrent(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::logger::unit_logger_concurrent(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_logger_concurrent);

#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_probe_lsf_directory(
    fcinfo: pg_sys::FunctionCallInfo,
) -> pg_sys::Datum {
    unit_probe::logger::unit_lsf_directory(crate::pg::srf::Call::from_raw(fcinfo))
}
pg_function_info_v1!(pg_finfo_ppbl_probe_lsf_directory);
