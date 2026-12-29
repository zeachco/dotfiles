// los -- the llama.cpp router's daemon and TUI, one binary.
//
//   los                 the TUI (the old `los` fzf menu, live off the daemon)
//   los daemon          the background process: polls the router, keeps the
//                       resident snapshot + measured footprints, replays them
//                       when the router comes up empty, feeds herdr, serves the
//                       control API on $XDG_RUNTIME_DIR/los.sock
//   los status          the resources view (--line for the plain herdr one)
//   los models          the id list scripts used to read via _los_model_ids
//   los remotes         the federated peers and what the daemon last saw
//   los remote ...      add / remove / test a federated peer
//   los serve-from ...  pin a model id to the box that serves it
//   los load|unload     one model in or out
//   los delete          a model's files off the disk (the TUI menu's action)
//   los drain [--idle]  unload everything / everything not generating
//   los check           the preset ini's sections vs the router's live ids
//   los stop|start      the router unit down / back up (the daemon keeps
//                       running and replays the resident set on start)
//   los restart         restart the router daemon, reachable or not
//   los snapshot        record what is resident now
//   los tts ...         the resident Kokoro TTS
//   los serve [...]     run the router in the FOREGROUND (the old los-server)
//   los herdr startup   the herdr plugin's once-per-session hook
//   los addons          the compiled-in addons and their state
//   los addon <name> on|off
//   los monitoring [status|snapshot|usage]
//                       enable or disable one addon (the TUI's ^P palette)

mod addons;
mod api;
mod capture;
mod cli;
mod config;
mod daemon;
mod fmt;
mod gpu;
mod herdr;
mod hoststats;
mod http;
mod mem;
mod metrics;
mod model_presets;
mod overrides;
mod proxy;
mod remotes;
mod restore;
mod router;
mod serve;
mod state;
mod tts;
mod tui;
mod util;

/// The version stamp, baked at compile time (build.rs): the crate version and
/// the git describe of the tree it was built from. The daemon reports it in
/// every `status` reply; the TUI compares, and offers ^u when the daemon runs
/// an older build.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " ", env!("LOS_GIT"));

/// The build time (unix secs), for the older/newer comparison.
pub fn build_secs() -> u64 {
    env!("LOS_BUILD_SECS").parse().unwrap_or(0)
}

const USAGE: &str = "\
los -- the llama.cpp router's daemon and TUI

usage: los [command]

  (no command)     the TUI: every model, its state and its memory, live
  daemon           the background daemon: watches the router, keeps the
                   resident snapshot + measured footprints, replays them when
                   the router comes up empty, feeds herdr, serves the control
                   API on $XDG_RUNTIME_DIR/los.sock, and (on :7080) the request
                   path: the `auto` alias, the auto-* tiers, the slot leases
                   and the request log
  status           resources view (--line: plain one-liner, --wait: block on key)
  models           model ids (--resident | --loaded | --status)
  remotes          the federated peers and what the daemon last saw
  remote [add <url> [name] | remove <name> | test <name|url>]
                   manage the peer list this box federates with
  serve-from [<model> [<server> | --clear]]
                   which box serves a model id more than one lists
  load <model>     load a model and wait until it reports loaded. When it
                   does not fit, propose unloading the loaded models that
                   would free room (--yes skips the prompt, for scripts)
  unload <model>   unload a model, keeping the router up
  delete <model>   delete a model's files from disk (frees space; the TUI's
                   enter menu offers the same, behind a confirmation)
  drain [--idle]   unload everything / everything not generating
  check            preset ini sections vs the router's live ids
  stop             stop the router unit (the los daemon keeps running and
                   replays the resident set when the router comes back)
  start            start the router unit and wait until it answers
  restart          restart the router daemon (reachable or not)
  snapshot         record what is resident right now
  tts [status|load|unload|speak TEXT]
                   the resident Kokoro TTS (kokoro-tts.service)
  voice [status|speak TEXT]
                   the voice addon's speak path: Kokoro when loaded (or when
                   the request allows the load), system TTS otherwise
  serve [args]     run the router in the FOREGROUND (dev tool)
  herdr startup    the herdr plugin's once-per-session hook
  addons           list the compiled-in addons and their state (on/off)
  addon <name> on|off
                   enable or disable one addon (the daemon's plugins; the
                   TUI's ^P palette opens the same toggles)
  monitoring [status|snapshot|usage]
                   the monitoring addon's captured chats and token usage;
                   the full interactive view is the TUI's monitoring view (^M chats, ^S stats)
  huggingface [search <query>|details <repo>|download <repo>|job|cancel]
                   the huggingface addon: search GGUF repos, show the
                   recommended context, download the picked quant into the
                   router's directory (the TUI's model filter is the
                   interactive path -- type more than 3 characters)
  overlay <event>
                   push an overlay event to the addons -- a temporary
                   animation that overrides the default pattern until it
                   finishes or expires (voice: listening/done/clear)
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        None | Some("tui") => tui::run(),
        Some("daemon") => daemon::run(),
        Some("status") => cli::status(&args[1..]),
        Some("models") => cli::models(&args[1..]),
        Some("remotes") => cli::remotes(&args[1..]),
        Some("remote") => cli::remote(&args[1..]),
        Some("serve-from") => cli::serve_from(&args[1..]),
        Some("load") => cli::load(&args[1..]),
        Some("unload") => cli::unload(&args[1..]),
        Some("delete") => cli::delete(&args[1..]),
        Some("drain") => cli::drain(&args[1..]),
        Some("check") => cli::check(&args[1..]),
        Some("stop") => cli::stop(&args[1..]),
        Some("start") => cli::start(&args[1..]),
        Some("restart") => cli::restart(&args[1..]),
        Some("snapshot") => cli::snapshot(&args[1..]),
        Some("tts") => cli::tts_cmd(&args[1..]),
        Some("voice") => cli::voice_cmd(&args[1..]),
        Some("serve") => serve::run(&args[1..]),
        Some("herdr") => cli::herdr_cmd(&args[1..]),
        Some("addons") => cli::addons(&args[1..]),
        Some("monitoring") => cli::monitoring(&args[1..]),
        Some("huggingface") => cli::huggingface(&args[1..]),
        Some("addon") => cli::addon_cmd(&args[1..]),
        Some("overlay") => cli::overlay(&args[1..]),
        Some("-h") | Some("--help") | Some("help") => {
            print!("{USAGE}");
            0
        }
        Some(other) => {
            eprintln!("los: unknown command '{other}'\n");
            eprint!("{USAGE}");
            1
        }
    };
    std::process::exit(code);
}
