use rustyline::completion::{Completer, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::{FileHistory, History};
use rustyline::validate::Validator;
use rustyline::{CompletionType, Config, EditMode};
use rustyline::{Context, Editor, Helper, Result};
use std::collections::HashSet;
use std::env;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

// --- 1. AUTOCOMPLETE HELPER ---

#[derive(Default)]
struct ShellHelper;

impl Completer for ShellHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> Result<(usize, Vec<Self::Candidate>)> {
        let (start, prefix) = match line[..pos].rfind(' ') {
            Some(idx) => (idx + 1, &line[idx + 1..pos]),
            None => (0, &line[..pos]),
        };

        let mut candidates: Vec<(String, bool)> = Vec::new(); // (replacement_text, is_dir)
        let is_command = start == 0;
        let mut seen: HashSet<String> = HashSet::new();

        if is_command {
            // 1. Builtins
            let builtins = vec!["echo", "exit", "type", "history", "pwd", "cd"];
            for cmd in builtins {
                if cmd.starts_with(prefix) {
                    seen.insert(cmd.to_string());
                    candidates.push((cmd.to_string(), false));
                }
            }

            // 2. External Executables (PATH)
            if let Ok(path_var) = env::var("PATH") {
                for path_str in env::split_paths(&path_var) {
                    if let Ok(entries) = std::fs::read_dir(path_str) {
                        for entry in entries.flatten() {
                            if let Ok(name) = entry.file_name().into_string() {
                                if name.starts_with(prefix) && !seen.contains(&name) {
                                    // Check if executable
                                    let path = entry.path();
                                    if let Ok(metadata) = path.metadata() {
                                        if metadata.permissions().mode() & 0o111 != 0 {
                                            seen.insert(name.clone());
                                            candidates.push((name, false));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // 3. Filename Arguments (Current & Nested)
            let (dir_part, file_prefix) = match prefix.rsplit_once('/') {
                Some((d, p)) => (Some(d), p),
                None => (None, prefix),
            };

            let search_dir = match dir_part {
                Some(d) if d.is_empty() => "/".to_string(),
                Some(d) => d.to_string(),
                None => ".".to_string(),
            };

            if let Ok(entries) = std::fs::read_dir(&search_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let is_dir = path.is_dir();
                    if let Ok(name) = entry.file_name().into_string() {
                        if name.starts_with(file_prefix) {
                            // Construct full relative path for replacement
                            let replacement = if let Some(d) = dir_part {
                                if d.is_empty() {
                                    format!("/{}", name)
                                } else {
                                    format!("{}/{}", d, name)
                                }
                            } else {
                                name.clone()
                            };
                            candidates.push((replacement, is_dir));
                        }
                    }
                }
            }
        }

        if candidates.is_empty() {
            // No matches: Ring Bell
            let _ = io::stdout().write_all(b"\x07");
            let _ = io::stdout().flush();
            return Ok((start, vec![]));
        }

        // Sort alphabetically by replacement text
        candidates.sort_by(|a, b| a.0.cmp(&b.0));

        // EXACTLY ONE MATCH
        if candidates.len() == 1 {
            let (mut replacement, is_dir) = candidates.pop().unwrap();
            if is_dir {
                replacement.push('/');
            } else {
                replacement.push(' ');
            }
            return Ok((
                start,
                vec![Pair {
                    display: replacement.clone(),
                    replacement,
                }],
            ));
        }

        // MULTIPLE MATCHES
        // Let rustyline handle LCP completion, Bell, and Listing.
        let pairs = candidates
            .into_iter()
            .map(|(rep, is_dir)| {
                // For display in the list view, we want just the filename part, plus a slash if dir
                let filename = if let Some((_, name)) = rep.rsplit_once('/') {
                    name.to_string()
                } else {
                    rep.clone()
                };
                
                let display = if is_dir {
                    format!("{}/", filename)
                } else {
                    filename
                };

                Pair {
                    display,
                    replacement: rep, // Raw replacement allows rustyline to calculate correct LCP
                }
            })
            .collect();
            
        Ok((start, pairs))
    }
}

impl Helper for ShellHelper {}
impl Hinter for ShellHelper {
    type Hint = String;
    fn hint(&self, _line: &str, _pos: usize, _ctx: &Context<'_>) -> Option<String> {
        None
    }
}
impl Highlighter for ShellHelper {}
impl Validator for ShellHelper {}

// --- 2. UTILS & PARSING ---

pub fn get_path_executable(command: &str) -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for path_str in env::split_paths(&path_var) {
            let full_path = path_str.join(command);
            if full_path.is_file() {
                if let Ok(metadata) = full_path.metadata() {
                    if metadata.permissions().mode() & 0o111 != 0 {
                        return Some(full_path);
                    }
                }
            }
        }
    }
    None
}

pub fn parse_input(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current_arg = String::new();
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                while let Some(&next_c) = chars.peek() {
                    if next_c == '\'' {
                        chars.next();
                        break;
                    }
                    current_arg.push(chars.next().unwrap());
                }
            }
            '"' => {
                while let Some(&next_c) = chars.peek() {
                    if next_c == '"' {
                        chars.next();
                        break;
                    } else if next_c == '\\' {
                        chars.next();
                        if let Some(&escaped) = chars.peek() {
                            match escaped {
                                '\\' | '$' | '"' | '\n' => {
                                    current_arg.push(chars.next().unwrap());
                                }
                                _ => {
                                    current_arg.push('\\');
                                    current_arg.push(chars.next().unwrap());
                                }
                            }
                        }
                    } else {
                        current_arg.push(chars.next().unwrap());
                    }
                }
            }
            '\\' => {
                if let Some(next_c) = chars.next() {
                    current_arg.push(next_c);
                }
            }
            ' ' => {
                if !current_arg.is_empty() {
                    args.push(current_arg);
                    current_arg = String::new();
                }
            }
            _ => current_arg.push(c),
        }
    }

    if !current_arg.is_empty() {
        args.push(current_arg);
    }

    args
}

// --- 3. COMMAND STRUCTURES ---

#[derive(Debug, PartialEq)]
enum RedirectMode {
    None,
    Write(String),
    Append(String),
    WriteErr(String),
    AppendErr(String),
}

struct ShellCommand {
    name: String,
    args: Vec<String>,
    redirect: RedirectMode,
}

impl ShellCommand {
    fn new(input_parts: Vec<String>) -> Option<Self> {
        if input_parts.is_empty() {
            return None;
        }

        let mut args = input_parts;
        let mut redirect = RedirectMode::None;

        if args.len() >= 3 {
            let last_idx = args.len() - 1;
            let op_idx = args.len() - 2;

            match args[op_idx].as_str() {
                ">" | "1>" => {
                    redirect = RedirectMode::Write(args.remove(last_idx));
                    args.remove(op_idx);
                }
                ">>" | "1>>" => {
                    redirect = RedirectMode::Append(args.remove(last_idx));
                    args.remove(op_idx);
                }
                "2>" => {
                    redirect = RedirectMode::WriteErr(args.remove(last_idx));
                    args.remove(op_idx);
                }
                "2>>" => {
                    redirect = RedirectMode::AppendErr(args.remove(last_idx));
                    args.remove(op_idx);
                }
                _ => {}
            }
        }

        Some(ShellCommand {
            name: args[0].clone(),
            args: args[1..].to_vec(),
            redirect,
        })
    }

    fn get_output(&self) -> io::Result<Box<dyn Write>> {
        match &self.redirect {
            RedirectMode::Write(path) => Ok(Box::new(File::create(path)?)),
            RedirectMode::Append(path) => Ok(Box::new(
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(path)?,
            )),
            RedirectMode::WriteErr(path) => {
                File::create(path)?;
                Ok(Box::new(io::stdout()))
            }
            RedirectMode::AppendErr(path) => {
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(path)?;
                Ok(Box::new(io::stdout()))
            }
            RedirectMode::None => Ok(Box::new(io::stdout())),
        }
    }
}

// --- 4. EXECUTION HANDLERS ---

fn run_echo(cmd: &ShellCommand, writer: &mut dyn Write) {
    let output_text = cmd.args.join(" ");
    writeln!(writer, "{}", output_text).unwrap();
}

fn run_pwd(_cmd: &ShellCommand, writer: &mut dyn Write) {
    if let Ok(path) = env::current_dir() {
        writeln!(writer, "{}", path.display()).unwrap();
    }
}

fn run_cd(cmd: &ShellCommand) {
    let args = &cmd.args;
    let path_str = if args.is_empty() {
        "~"
    } else {
        &args[0]
    };
    
    let path = if path_str == "~" {
        env::var("HOME").unwrap_or_else(|_| "/".to_string())
    } else if path_str.starts_with("~/") {
        if let Ok(home) = env::var("HOME") {
            format!("{}{}", home, &path_str[1..])
        } else {
            path_str.to_string()
        }
    } else {
        path_str.to_string()
    };
    
    let target = PathBuf::from(&path);
    if let Err(_) = env::set_current_dir(&target) {
        println!("cd: {}: No such file or directory", path_str);
    }
}

fn run_type(cmd: &ShellCommand, writer: &mut dyn Write) {
    if let Some(arg) = cmd.args.first() {
        let msg = match arg.as_str() {
            "echo" | "exit" | "type" | "history" | "pwd" | "cd" => format!("{} is a shell builtin", arg),
            _ => match get_path_executable(arg) {
                Some(path) => format!("{} is {}", arg, path.display()),
                None => format!("{}: not found", arg),
            },
        };
        writeln!(writer, "{}", msg).unwrap();
    }
}

fn run_external(cmd: &ShellCommand) {
    let stdout_target;
    let stderr_target;

    match &cmd.redirect {
        RedirectMode::Write(path) => {
            stdout_target = File::create(path)
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::inherit());
            stderr_target = Stdio::inherit();
        }
        RedirectMode::Append(path) => {
            stdout_target = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::inherit());
            stderr_target = Stdio::inherit();
        }
        RedirectMode::WriteErr(path) => {
            stdout_target = Stdio::inherit();
            stderr_target = File::create(path)
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::inherit());
        }
        RedirectMode::AppendErr(path) => {
            stdout_target = Stdio::inherit();
            stderr_target = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::inherit());
        }
        RedirectMode::None => {
            stdout_target = Stdio::inherit();
            stderr_target = Stdio::inherit();
        }
    };

    let output = Command::new(&cmd.name)
        .args(&cmd.args)
        .stdout(stdout_target)
        .stderr(stderr_target)
        .status();

    if output.is_err() {
        println!("{}: command not found", cmd.name);
    }
}

fn run_history(
    cmd: &ShellCommand,
    writer: &mut dyn Write,
    rl: &mut Editor<ShellHelper, FileHistory>,
    history_cursor: &mut usize,
) {
    if cmd.args.len() >= 2 {
        let path = &cmd.args[1];
        match cmd.args[0].as_str() {
            "-r" => {
                if let Ok(file) = File::open(path) {
                    let reader = io::BufReader::new(file);
                    for line in reader.lines() {
                        if let Ok(l) = line {
                            if !l.trim().is_empty() {
                                let _ = rl.add_history_entry(l);
                            }
                        }
                    }
                } else {
                    writeln!(writer, "history: failed to read history file").unwrap();
                }
                return;
            }
            "-w" => {
                if let Ok(mut file) = File::create(path) {
                    let history = rl.history();
                    for entry in history.iter() {
                        if let Err(_) = writeln!(file, "{}", entry) {
                            writeln!(writer, "history: failed to write history file").unwrap();
                            break;
                        }
                    }
                    *history_cursor = history.len();
                } else {
                    writeln!(writer, "history: failed to open file for writing").unwrap();
                }
                return;
            }
            "-a" => {
                match OpenOptions::new().append(true).create(true).open(path) {
                    Ok(mut file) => {
                        let history = rl.history();
                        let len = history.len();
                        for entry in history.iter().skip(*history_cursor) {
                            if let Err(_) = writeln!(file, "{}", entry) {
                                writeln!(writer, "history: failed to append to history file").unwrap();
                                break;
                            }
                        }
                        *history_cursor = len;
                    }
                    Err(_) => {
                        writeln!(writer, "history: failed to open file for appending").unwrap();
                    }
                }
                return;
            }
            _ => {}
        }
    }

    let mut start_index = 0;
    let history = rl.history();

    if let Some(arg) = cmd.args.get(0) {
        if let Ok(n) = arg.parse::<usize>() {
            if n < history.len() {
                start_index = history.len() - n;
            }
        }
    }

    for (i, entry) in history.iter().enumerate().skip(start_index) {
        writeln!(writer, "{:>5}  {}", i + 1, entry).unwrap();
    }
}

// --- 5. MAIN ---

fn main() -> Result<()> {
    let config = Config::builder()
        .completion_type(CompletionType::List)
        .edit_mode(EditMode::Emacs)
        .history_ignore_dups(false)?
        .build();
    let mut rl = Editor::with_config(config)?;
    rl.set_helper(Some(ShellHelper));

    let mut manual_history_cursor = 0;
    let mut histfile_loaded_count = 0;

    if let Ok(histfile_path) = env::var("HISTFILE") {
        if let Ok(file) = File::open(&histfile_path) {
            let reader = io::BufReader::new(file);
            for line in reader.lines() {
                if let Ok(l) = line {
                    if !l.trim().is_empty() {
                        let _ = rl.add_history_entry(l);
                    }
                }
            }
            histfile_loaded_count = rl.history().len();
        }
    }

    loop {
        let readline = rl.readline("$ ");
        match readline {
            Ok(line) => {
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                rl.add_history_entry(input)?;

                if input.contains('|') {
                    let raw_commands: Vec<&str> = input.split('|').collect();

                    enum PreviousOutput {
                        Child(std::process::Child),
                        Buffer(Vec<u8>),
                        None,
                    }

                    let mut previous_output = PreviousOutput::None;

                    for (index, raw_cmd) in raw_commands.iter().enumerate() {
                        let parsed_args = parse_input(raw_cmd.trim());
                        let Some(cmd) = ShellCommand::new(parsed_args) else {
                            println!("Invalid command in pipeline");
                            break;
                        };

                        let is_last = index == raw_commands.len() - 1;
                        let prev_temp =
                            std::mem::replace(&mut previous_output, PreviousOutput::None);

                        match cmd.name.as_str() {
                            "echo" | "type" | "exit" | "history" | "pwd" | "cd" => {
                                drop(prev_temp);

                                if is_last {
                                    let mut stdout = io::stdout();
                                    match cmd.name.as_str() {
                                        "echo" => run_echo(&cmd, &mut stdout),
                                        "type" => run_type(&cmd, &mut stdout),
                                        "pwd" => run_pwd(&cmd, &mut stdout),
                                        "cd" => run_cd(&cmd),
                                        "history" => run_history(&cmd, &mut stdout, &mut rl, &mut manual_history_cursor),
                                        _ => {}
                                    }
                                    previous_output = PreviousOutput::None;
                                } else {
                                    let mut buffer = Vec::new();
                                    match cmd.name.as_str() {
                                        "echo" => run_echo(&cmd, &mut buffer),
                                        "type" => run_type(&cmd, &mut buffer),
                                        "pwd" => run_pwd(&cmd, &mut buffer),
                                        "cd" => run_cd(&cmd),
                                        "history" => run_history(&cmd, &mut buffer, &mut rl, &mut manual_history_cursor),
                                        _ => {}
                                    }
                                    previous_output = PreviousOutput::Buffer(buffer);
                                }
                            }

                            _ => {
                                let (stdin, buffer_to_write) = match prev_temp {
                                    PreviousOutput::Child(mut child) => {
                                        let out = child.stdout.take().unwrap();
                                        (Stdio::from(out), None)
                                    }
                                    PreviousOutput::Buffer(data) => (Stdio::piped(), Some(data)),
                                    PreviousOutput::None => (Stdio::inherit(), None),
                                };

                                let stdout = if is_last {
                                    Stdio::inherit()
                                } else {
                                    Stdio::piped()
                                };

                                let child = Command::new(&cmd.name)
                                    .args(&cmd.args)
                                    .stdin(stdin)
                                    .stdout(stdout)
                                    .spawn();

                                match child {
                                    Ok(mut child_process) => {
                                        if let Some(data) = buffer_to_write {
                                            if let Some(mut child_stdin) =
                                                child_process.stdin.take()
                                            {
                                                let _ = child_stdin.write_all(&data);
                                            }
                                        }

                                        if is_last {
                                            let _ = child_process.wait();
                                            previous_output = PreviousOutput::None;
                                        } else {
                                            previous_output = PreviousOutput::Child(child_process);
                                        }
                                    }
                                    Err(_) => {
                                        println!("{}: command not found", cmd.name);
                                        previous_output = PreviousOutput::None;
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    if let PreviousOutput::Child(mut child) = previous_output {
                        let _ = child.wait();
                    }

                    continue;
                }

                let parsed_args = parse_input(input);
                let Some(cmd) = ShellCommand::new(parsed_args) else {
                    continue;
                };

                match cmd.name.as_str() {
                    "exit" => break,
                    "echo" => {
                        if let Ok(mut writer) = cmd.get_output() {
                            run_echo(&cmd, &mut *writer);
                        }
                    }
                    "type" => {
                        if let Ok(mut writer) = cmd.get_output() {
                            run_type(&cmd, &mut *writer);
                        }
                    }
                    "history" => {
                        if let Ok(mut writer) = cmd.get_output() {
                            run_history(&cmd, &mut *writer, &mut rl, &mut manual_history_cursor);
                        }
                    }
                    "pwd" => {
                        if let Ok(mut writer) = cmd.get_output() {
                            run_pwd(&cmd, &mut *writer);
                        }
                    }
                    "cd" => {
                        run_cd(&cmd);
                    }
                    _ => run_external(&cmd),
                }
            }
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(err) => {
                println!("Error: {:?}", err);
                break;
            }
        }
    }

    if let Ok(histfile_path) = env::var("HISTFILE") {
         let history = rl.history();
         if history.len() > histfile_loaded_count {
             if let Ok(mut file) = OpenOptions::new().append(true).create(true).open(histfile_path) {
                 for entry in history.iter().skip(histfile_loaded_count) {
                      let _ = writeln!(file, "{}", entry);
                 }
             }
         }
    }

    Ok(())
}