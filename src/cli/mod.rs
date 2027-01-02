pub(crate) mod args;
pub(crate) mod doctor;
pub(crate) mod eval;
#[cfg(test)]
mod tests;
pub(crate) mod watch;

#[cfg(test)]
use crate::{default_build_idx, dsl, graph, scan, tools};
#[cfg(test)]
use args::infer_repo_root;
pub(crate) use args::{
    find_budget, find_flag, idx_path_arg, json_esc, parse_build_args, parse_extract_args,
    parse_grep_args, parse_positional_arg, read_hist, reject_unknown_flags,
};
pub(crate) use doctor::cmd_doctor;
pub(crate) use eval::{cmd_eval, cmd_init, print_help, subcommand_help};
#[cfg(test)]
use eval::{extract_json_arr, extract_json_str};
pub(crate) use watch::cmd_watch;
