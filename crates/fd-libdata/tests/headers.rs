//! Differential checks of the data against real headers, by the C compilers on this machine.
//!
//! Each declaration of the data is re-declared in a translation unit that includes the real
//! headers: C requires a redeclaration to have a compatible type, so the compiler reports every
//! prototype, typedef or data symbol that disagrees. Record layouts and constants become
//! `_Static_assert`s. `noreturn` is checked in both directions with `-Werror=return-type`: a
//! non-void function whose body is one call falls off its end exactly when the callee returns.
//!
//!   sysv-amd64    host `cc` (gcc) on /usr/include: an independent compiler and header copy
//!                 from the ones the glibc table was generated with (clang, zig's headers);
//!   win64         `zig cc -target x86_64-windows-gnu` on zig's mingw-w64 headers: the generator's
//!                 own input, so this checks generator, format, decoder and printer end to end;
//!   darwin-arm64  `zig cc -target aarch64-macos` on zig's Darwin libc headers: checks the
//!                 open-decomp tables (generated from a newer macOS SDK) against another SDK.
//!
//! A suite is skipped with a notice when its compiler is missing.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;

use fd_libdata::{Abi, Library, Prototype, Type, TypeId, TypeTable};

/// Whether the type has a C spelling the compiler can check: no code pointer without a
/// signature (`fnptr_t` is ours), no tagless enum, no unnamed member record.
fn checkable(types: &TypeTable, ty: TypeId, depth: u32) -> bool {
    if depth > 32 {
        return false;
    }
    match types.get(ty) {
        Type::FnPtr(None) => false,
        Type::FnPtr(Some(sig)) => types.sig(sig).is_some_and(|sig| {
            checkable(types, sig.ret, depth + 1)
                && types.sig_params(sig).iter().all(|&param| checkable(types, param, depth + 1))
        }),
        Type::Pointer { to, .. } | Type::Array { of: to, .. } => checkable(types, to, depth + 1),
        Type::Enum { name, .. } => !types.name(name).is_empty(),
        Type::Record(name) => !types.name(name).contains('.'),
        // A typedef is spelled by its name; its definition is checked on its own.
        _ => true,
    }
}

/// The typedef names a type mentions, each with the type it is defined as.
fn typedefs(types: &TypeTable, ty: TypeId, out: &mut BTreeMap<String, String>, depth: u32) {
    if depth > 32 {
        return;
    }
    match types.get(ty) {
        Type::Typedef { name, to } => {
            let name = types.name(name).to_owned();
            if let std::collections::btree_map::Entry::Vacant(entry) = out.entry(name) {
                let target = match types.get(to) {
                    // A tagless enum has no spelling: its typedef is checked by size and sign.
                    Type::Enum { name: tag, underlying } if types.name(tag).is_empty() => {
                        format!("!{}", types.abi().int(underlying).signed)
                    }
                    _ if checkable(types, to, 0) => types.display_named(to, "$").to_string(),
                    _ => String::new(),
                };
                entry.insert(target);
                typedefs(types, to, out, depth + 1);
            }
        }
        Type::Pointer { to, .. } | Type::Array { of: to, .. } => typedefs(types, to, out, depth + 1),
        Type::FnPtr(Some(sig)) => {
            if let Some(sig) = types.sig(sig) {
                typedefs(types, sig.ret, out, depth + 1);
                for &param in types.sig_params(sig) {
                    typedefs(types, param, out, depth + 1);
                }
            }
        }
        _ => {}
    }
}

struct Suite {
    abi: Abi,
    name: &'static str,
    compiler: Vec<String>,
    includes: Vec<&'static str>,
    /// Families whose prototypes and data symbols are checked.
    families: &'static [&'static str],
    records: bool,
    constants: bool,
}

/// What a compile said about the numbered declarations of one kind.
#[derive(Default)]
struct Verdicts {
    /// kind -> index -> first error message.
    errors: BTreeMap<String, BTreeMap<usize, String>>,
}

impl Verdicts {
    fn error(&self, kind: &str, index: usize) -> Option<&str> {
        self.errors.get(kind)?.get(&index).map(String::as_str)
    }
}

impl Suite {
    fn preamble(&self) -> String {
        let mut source = String::from(
            "#include <stdarg.h>\n#include <stdbool.h>\n#include <stdint.h>\n#include <stddef.h>\n",
        );
        for header in &self.includes {
            let _ = writeln!(source, "#if __has_include(<{header}>)\n#include <{header}>\n#endif");
        }
        source
    }

    /// Compiles `body` after the headers and collects the errors by `#line` marker.
    fn compile(&self, pass: &str, body: &str) -> Verdicts {
        let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let path = directory.join(format!("headers-{}-{pass}.c", self.name));
        std::fs::write(&path, self.preamble() + body).expect("write the check source");
        let output = Command::new(&self.compiler[0])
            .args(&self.compiler[1..])
            .arg(&path)
            // Stray compiler outputs land with the check sources.
            .current_dir(&directory)
            .output()
            .expect("run the compiler");
        let mut verdicts = Verdicts::default();
        for line in String::from_utf8_lossy(&output.stderr).lines() {
            // `fd-<kind>:<index>:<column>: error: <message>`
            let Some(at) = line.find("fd-") else { continue };
            let Some((location, message)) = line[at + 3..].split_once(": error: ") else { continue };
            let mut parts = location.split(':');
            let (Some(kind), Some(index)) = (parts.next(), parts.next().and_then(|index| index.parse().ok()))
            else {
                continue;
            };
            verdicts
                .errors
                .entry(kind.to_owned())
                .or_default()
                .entry(index)
                .or_insert_with(|| message.to_owned());
        }
        verdicts
    }
}

/// One line of the check source, attributed to declaration `index` of `kind`.
fn marked(body: &mut String, kind: &str, index: usize, code: &str) {
    let _ = writeln!(body, "#line {index} \"fd-{kind}\"\n{code}");
}

struct Report {
    checked: usize,
    undeclared: usize,
    uncheckable: usize,
    mismatches: Vec<String>,
}

fn unnamed_declaration(library: &Library, prototype: &Prototype, name: &str) -> String {
    let types = library.types(prototype);
    let mut params: Vec<String> =
        library.params(prototype).iter().map(|param| types.display(param.ty).to_string()).collect();
    if prototype.variadic {
        params.push("...".to_owned());
    } else if params.is_empty() {
        params.push("void".to_owned());
    }
    types.display_named(prototype.ret, &format!("({name})({})", params.join(", "))).to_string()
}

fn run(suite: &Suite) -> Option<Report> {
    if Command::new(&suite.compiler[0]).arg("--version").output().is_err() {
        println!("SKIPPED {}: {} not found", suite.name, suite.compiler[0]);
        return None;
    }
    let library = Library::for_abi(suite.abi);
    let prototypes: Vec<&Prototype> = library
        .prototypes()
        .filter(|prototype| suite.families.contains(&library.family(prototype)))
        .collect();
    let variables: Vec<_> = library
        .variables()
        .filter(|variable| suite.families.contains(&library.variable_family(variable)))
        .collect();
    let records: Vec<_> = if suite.records { library.records().iter().collect() } else { Vec::new() };
    let mut report = Report { checked: 0, undeclared: 0, uncheckable: 0, mismatches: Vec::new() };

    // Pass 1: what do the headers declare at all?
    let mut probe = String::new();
    for (index, prototype) in prototypes.iter().enumerate() {
        marked(&mut probe, "function", index, &format!("void *fd_f{index} = (void *)&{};", prototype.name));
    }
    for (index, variable) in variables.iter().enumerate() {
        marked(&mut probe, "variable", index, &format!("void *fd_v{index} = (void *)&{};", variable.name));
    }
    for (index, record) in records.iter().enumerate() {
        if !record.name.contains('.') {
            marked(
                &mut probe,
                "record",
                index,
                &format!("enum {{ fd_r{index} = sizeof({}) }};", record.name),
            );
        }
    }
    let declared = suite.compile("probe", &probe);

    // Pass 2: redeclare what they declare.
    let mut body = String::new();
    let mut used_typedefs = BTreeMap::new();
    let mut function_checked = vec![false; prototypes.len()];
    let mut returns_checked = vec![false; prototypes.len()];
    for (index, prototype) in prototypes.iter().enumerate() {
        if declared.error("function", index).is_some() {
            report.undeclared += 1;
            continue;
        }
        let types = library.types(prototype);
        let params = library.params(prototype);
        if !checkable(types, prototype.ret, 0) || !params.iter().all(|param| checkable(types, param.ty, 0)) {
            report.uncheckable += 1;
            continue;
        }
        function_checked[index] = true;
        typedefs(types, prototype.ret, &mut used_typedefs, 0);
        for param in params {
            typedefs(types, param.ty, &mut used_typedefs, 0);
        }
        marked(
            &mut body,
            "function",
            index,
            &format!("{};", unnamed_declaration(library, prototype, prototype.name)),
        );
        // A record cannot be passed as `0`; those few are not checked for noreturn.
        returns_checked[index] = params.iter().all(|param| types.scalar(param.ty).is_some());
    }
    let mut variable_checked = vec![false; variables.len()];
    for (index, variable) in variables.iter().enumerate() {
        let types = library.variable_types(variable);
        if declared.error("variable", index).is_some() {
            report.undeclared += 1;
        } else if !checkable(types, variable.ty, 0) {
            report.uncheckable += 1;
        } else {
            variable_checked[index] = true;
            typedefs(types, variable.ty, &mut used_typedefs, 0);
            // `const` on the object itself goes with the declarator: `char *const name`.
            let name =
                if variable.is_const { format!("const {}", variable.name) } else { variable.name.to_owned() };
            marked(
                &mut body,
                "variable",
                index,
                &format!("extern {};", types.display_named(variable.ty, &name)),
            );
        }
    }
    let typedef_list: Vec<(&String, &String)> = used_typedefs.iter().collect();
    for (index, (name, target)) in typedef_list.iter().enumerate() {
        if let Some(signed) = target.strip_prefix('!') {
            let sign = if signed == "true" { "<" } else { ">" };
            let check =
                format!("_Static_assert(sizeof({name}) == 4 && ({name})-1 {sign} ({name})0, \"enum\");");
            marked(&mut body, "typedef", index, &check);
        } else if !target.is_empty() {
            let object = format!("fd_t{index}");
            let check = format!("extern {}; extern {name} {object};", target.replace('$', &object));
            marked(&mut body, "typedef", index, &check);
        }
    }
    let record_types = library.record_types();
    let mut record_checked = vec![false; records.len()];
    let mut field_count = 0;
    for (index, record) in records.iter().enumerate() {
        if record.name.contains('.') {
            continue;
        }
        if declared.error("record", index).is_some() {
            report.undeclared += 1;
            continue;
        }
        record_checked[index] = true;
        let (Some(size), Some(align)) = (record.size, record.align) else { continue };
        let name = record.name;
        let mut checks =
            format!("_Static_assert(sizeof({name}) == {size} && _Alignof({name}) == {align}, \"size\");");
        for field in library.fields(record) {
            let _ = write!(
                checks,
                " _Static_assert(__builtin_offsetof({name}, {}) == {}, \"offset\");",
                field.name, field.offset
            );
            field_count += 1;
        }
        marked(&mut body, "record", index, &checks);
        for (at, field) in library.fields(record).iter().enumerate() {
            if checkable(record_types, field.ty, 0) {
                let object = format!("fd_m{index}_{at}");
                let ours = record_types.display_named(field.ty, &object);
                let check =
                    format!("extern __typeof__((({name} *)0)->{}) {object}; extern {ours};", field.name);
                marked(&mut body, "field", index * 1000 + at, &check);
            }
        }
    }
    let mut constants = Vec::new();
    if suite.constants {
        // Every name of every constant set, with this ABI's value.
        for prototype in library.prototypes() {
            for index in 0..library.params(prototype).len() {
                if let Some(set) = library.constant_set(prototype.name, index) {
                    for (name, _) in set.names(128) {
                        if let (Some(value), false) =
                            (library.constant(name), constants.iter().any(|&(known, _)| known == name))
                        {
                            constants.push((name, value));
                        }
                    }
                }
            }
        }
        for (index, (name, value)) in constants.iter().enumerate() {
            let check = format!(
                "#ifdef {name}\n_Static_assert((long long)({name}) == {value}LL, \"value\");\n#else\n#error fd-undefined\n#endif"
            );
            marked(&mut body, "constant", index, &check);
        }
    }
    let verdicts = suite.compile("check", &body);

    // Pass 3: one-call bodies of the functions whose redeclaration was accepted. On their own,
    // because clang skips its flow analysis in a translation unit that has other errors.
    let mut calls = String::new();
    for (index, prototype) in prototypes.iter().enumerate() {
        returns_checked[index] &= function_checked[index] && verdicts.error("function", index).is_none();
        if returns_checked[index] {
            let arguments = vec!["0"; library.params(prototype).len()].join(", ");
            let call = format!("int fd_n{index}(void) {{ ({})({arguments}); }}", prototype.name);
            marked(&mut calls, "returns", index, &call);
        }
    }
    let returns = suite.compile("returns", &calls);

    for (index, prototype) in prototypes.iter().enumerate() {
        if !function_checked[index] {
            continue;
        }
        report.checked += 1;
        if let Some(message) = verdicts.error("function", index) {
            report.mismatches.push(format!(
                "{}: {} ({message})",
                prototype.name,
                library.declaration(prototype)
            ));
        }
        // The one-call body falls off its end (an error) exactly when the callee returns.
        if returns_checked[index] {
            match (prototype.noreturn, returns.error("returns", index)) {
                // data/noreturn.txt lists what the data adds beyond the headers, by judgement.
                (true, Some(_)) if judged_noreturn().any(|name| name == prototype.name) => {}
                (true, Some(_)) => report
                    .mismatches
                    .push(format!("{}: listed noreturn, the header says it returns", prototype.name)),
                (false, None) => report
                    .mismatches
                    .push(format!("{}: the header says noreturn, the data does not", prototype.name)),
                _ => {}
            }
        }
    }
    for (index, variable) in variables.iter().enumerate() {
        if variable_checked[index] {
            report.checked += 1;
            if let Some(message) = verdicts.error("variable", index) {
                report.mismatches.push(format!("variable {}: {message}", variable.name));
            }
        }
    }
    for (index, (name, target)) in typedef_list.iter().enumerate() {
        if !target.is_empty() {
            report.checked += 1;
            if let Some(message) = verdicts.error("typedef", index) {
                report.mismatches.push(format!("typedef {name} = {target}: {message}"));
            }
        }
    }
    for (index, record) in records.iter().enumerate() {
        if record_checked[index] {
            report.checked += 1;
            if let Some(message) = verdicts.error("record", index) {
                report.mismatches.push(format!("record {}: {message}", record.name));
            }
            for (at, field) in library.fields(record).iter().enumerate() {
                if let Some(message) = verdicts.error("field", index * 1000 + at) {
                    report.mismatches.push(format!("field {}.{}: {message}", record.name, field.name));
                }
            }
        }
    }
    for (index, (name, value)) in constants.iter().enumerate() {
        match verdicts.error("constant", index) {
            Some(message) if message.contains("fd-undefined") => report.undeclared += 1,
            Some(message) => report.mismatches.push(format!("constant {name} = {value:#x}: {message}")),
            None => report.checked += 1,
        }
    }
    println!(
        "{}: {} declarations agree with the headers ({} record fields), {} mismatches, {} not declared by these headers, {} without a C spelling",
        suite.name,
        report.checked - report.mismatches.len().min(report.checked),
        field_count,
        report.mismatches.len(),
        report.undeclared,
        report.uncheckable
    );
    for mismatch in &report.mismatches {
        println!("  MISMATCH {mismatch}");
    }
    Some(report)
}

/// Whether the headers on this machine are the release the checked tables were generated from
/// (or, for open-decomp's Darwin tables, measured with): the version in the tables' provenance
/// line against `getconf GNU_LIBC_VERSION` or `zig version`. With another release the differences
/// are printed but not asserted: they may be the headers', not the data's.
fn same_toolchain(suite: &Suite) -> bool {
    let library = Library::for_abi(suite.abi);
    let family = suite.families.first().copied().unwrap_or("");
    let provenance = match suite.abi {
        Abi::DarwinArm64 => library.records().first().map(|record| library.record_provenance(record)),
        _ => library
            .prototypes()
            .find(|prototype| library.family(prototype) == family)
            .map(|p| library.provenance(p)),
    };
    let (program, args, prefix): (String, &[&str], &str) = match suite.abi {
        Abi::SysV => ("getconf".to_owned(), &["GNU_LIBC_VERSION"], "glibc "),
        _ => (zig(), &["version"], "zig "),
    };
    let output = Command::new(program).args(args).output().ok();
    let version =
        output.map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned()).unwrap_or_default();
    let version = version.strip_prefix(prefix).unwrap_or(&version);
    let same =
        !version.is_empty() && provenance.is_some_and(|text| text.contains(&format!("{prefix}{version} ")));
    if !same {
        println!(
            "NOTE {}: this machine has {prefix}{version}, the tables say `{}`: not asserted",
            suite.name,
            provenance.unwrap_or("")
        );
    }
    same
}

/// The function names data/noreturn.txt declares noreturn although their header does not.
fn judged_noreturn() -> impl Iterator<Item = &'static str> {
    let text = include_str!("../data/noreturn.txt");
    let sections = text.split("\n!").filter(|section| section.starts_with("noreturn "));
    sections.flat_map(|section| section.lines().skip(1)).filter_map(|line| line.split('|').next())
}

fn zig() -> String {
    std::env::var("ZIG").unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/.local/opt/zig/ziglang/zig")
    })
}

fn words(list: &'static str) -> Vec<&'static str> {
    list.split_whitespace().collect()
}

const GLIBC_HEADERS: &str = "aio.h aliases.h argp.h argz.h arpa/inet.h assert.h ctype.h dirent.h dlfcn.h endian.h
    envz.h err.h errno.h error.h execinfo.h fcntl.h fenv.h fnmatch.h fstab.h fts.h ftw.h getopt.h glob.h
    gnu/libc-version.h grp.h iconv.h ifaddrs.h inttypes.h langinfo.h libgen.h libintl.h link.h locale.h malloc.h
    math.h mcheck.h mntent.h monetary.h mqueue.h net/if.h netdb.h netinet/ether.h netinet/in.h nl_types.h
    obstack.h poll.h printf.h pthread.h pty.h pwd.h regex.h resolv.h sched.h search.h semaphore.h setjmp.h
    sgtty.h shadow.h signal.h spawn.h stdio.h stdio_ext.h stdlib.h string.h strings.h sys/auxv.h sys/epoll.h
    sys/eventfd.h sys/file.h sys/fsuid.h sys/inotify.h sys/ioctl.h sys/ipc.h sys/mman.h sys/mount.h sys/msg.h
    sys/personality.h sys/prctl.h sys/ptrace.h sys/quota.h sys/random.h sys/resource.h sys/select.h sys/sem.h
    sys/sendfile.h sys/shm.h sys/signalfd.h sys/socket.h sys/stat.h sys/statfs.h sys/statvfs.h sys/swap.h
    sys/syscall.h sys/sysinfo.h sys/sysmacros.h sys/time.h sys/timeb.h sys/timerfd.h sys/times.h sys/timex.h
    sys/types.h sys/uio.h sys/un.h sys/utsname.h sys/vfs.h sys/wait.h sys/xattr.h syslog.h termios.h threads.h
    time.h ttyent.h uchar.h ucontext.h ulimit.h unistd.h utime.h utmp.h utmpx.h wchar.h wctype.h wordexp.h
    elf.h";

const CRT_HEADERS: &str = "assert.h conio.h ctype.h direct.h dos.h errno.h fcntl.h fenv.h float.h inttypes.h io.h
    locale.h malloc.h math.h mbctype.h mbstring.h memory.h process.h search.h setjmp.h share.h signal.h stdio.h
    stdlib.h string.h strings.h sys/locking.h sys/stat.h sys/timeb.h sys/types.h sys/utime.h time.h uchar.h
    wchar.h wctype.h";

const WINDOWS_HEADERS: &str = "winsock2.h ws2tcpip.h mswsock.h windows.h winternl.h ntsecapi.h aclapi.h sddl.h
    lm.h shellapi.h shlobj.h shlwapi.h shellscalingapi.h tlhelp32.h psapi.h dbghelp.h wincrypt.h bcrypt.h
    ncrypt.h wintrust.h ole2.h oleauto.h objbase.h commctrl.h commdlg.h uxtheme.h dwmapi.h imm.h usp10.h
    iphlpapi.h wininet.h setupapi.h cfgmgr32.h hidsdi.h userenv.h wtsapi32.h powrprof.h avrt.h mmsystem.h vfw.h
    dsound.h dinput.h xinput.h d3d9.h dxgi.h d3d11.h d3d12.h d3dcompiler.h dwrite.h GL/gl.h GL/glu.h pdh.h
    evntprov.h rpc.h sspi.h";

const DARWIN_HEADERS: &str =
    "ctype.h errno.h fenv.h inttypes.h locale.h math.h setjmp.h signal.h stdio.h stdlib.h
    string.h time.h wchar.h wctype.h aio.h arpa/inet.h dirent.h dlfcn.h fcntl.h fnmatch.h ftw.h glob.h grp.h
    iconv.h langinfo.h libgen.h net/if.h netdb.h netinet/in.h poll.h pthread.h pwd.h regex.h sched.h
    semaphore.h spawn.h strings.h sys/ipc.h sys/mman.h sys/msg.h sys/resource.h sys/select.h sys/sem.h
    sys/shm.h sys/socket.h sys/stat.h sys/statvfs.h sys/time.h sys/times.h sys/types.h sys/uio.h sys/un.h
    sys/utsname.h sys/wait.h syslog.h termios.h unistd.h utime.h wordexp.h copyfile.h execinfo.h fts.h
    getopt.h ifaddrs.h libkern/OSAtomic.h mach-o/dyld.h mach/mach.h mach/mach_time.h malloc/malloc.h
    os/lock.h sys/event.h sys/ioctl.h sys/mount.h sys/random.h sys/sysctl.h uuid/uuid.h";

fn windows_compiler() -> Vec<String> {
    let mut compiler = vec![zig()];
    compiler.extend(
        "cc -target x86_64-windows-gnu -x c -fsyntax-only -ferror-limit=0 -Werror=return-type -D_WIN32_WINNT=0x0A00 \
         -DSECURITY_WIN32 -DCOBJMACROS -DDIRECTINPUT_VERSION=0x0800"
            .split(' ')
            .map(String::from),
    );
    compiler
}

fn assert_only_known(report: &Report, known: &[&str]) {
    let unknown: Vec<&String> = report
        .mismatches
        .iter()
        .filter(|mismatch| !known.iter().any(|prefix| mismatch.starts_with(prefix)))
        .collect();
    assert!(unknown.is_empty(), "{} unexpected mismatches, first: {}", unknown.len(), unknown[0]);
}

#[test]
fn glibc_tables_agree_with_usr_include() {
    let suite = Suite {
        abi: Abi::SysV,
        name: "glibc",
        compiler:
            "cc -x c -S -o /dev/null -fmax-errors=0 -Werror=return-type -D_GNU_SOURCE -U_FORTIFY_SOURCE"
                .split(' ')
                .map(String::from)
                .collect(),
        includes: words(GLIBC_HEADERS),
        families: &["glibc"],
        records: true,
        constants: true,
    };
    let Some(report) = run(&suite) else { return };
    if !same_toolchain(&suite) {
        return;
    }
    assert_only_known(
        &report,
        &[
            // <libgen.h> defines `basename` as a macro for the POSIX `__xpg_basename`; the data
            // has both functions under their own names.
            "basename:",
            // clang has no `_FloatN` types, so glibc's headers typedef them for it; gcc has
            // distinct types of the same representation.
            "typedef _Float",
            // Transparent unions: passed as (and listed as) their first member.
            "typedef __CONST_SOCKADDR_ARG",
            "typedef __SOCKADDR_ARG",
            // `volatile` is not modelled.
            "typedef pthread_spinlock_t",
            "field struct aiocb.aio_buf",
            "field struct aiocb64.aio_buf",
            // Declared with an assembler name (`pthread_mutexattr_getrobust`); the row is that
            // symbol's alias, the redeclaration lacks the label.
            "pthread_mutexattr_getrobust_np:",
            "pthread_mutexattr_setrobust_np:",
            // <resolv.h> defines `p_type` as a macro.
            "record Elf64_Phdr",
            "field Elf64_Phdr.p_type",
        ],
    );
    assert!(report.checked > 2500, "only {} declarations were checked", report.checked);
}

#[test]
fn windows_crt_table_agrees_with_mingw_headers() {
    let suite = Suite {
        abi: Abi::Win64,
        name: "windows-crt",
        compiler: windows_compiler(),
        includes: words(CRT_HEADERS),
        families: &["crt"],
        records: false,
        constants: false,
    };
    let Some(report) = run(&suite) else { return };
    if !same_toolchain(&suite) {
        return;
    }
    assert_only_known(&report, &[]);
    assert!(report.checked > 1500, "only {} declarations were checked", report.checked);
}

#[test]
fn windows_api_tables_agree_with_mingw_headers() {
    let library = Library::for_abi(Abi::Win64);
    let families: Vec<&'static str> =
        library.families().filter(|family| !matches!(*family, "crt" | "cxx" | "winhttp")).collect();
    let suite = Suite {
        abi: Abi::Win64,
        name: "windows-api",
        compiler: windows_compiler(),
        includes: words(WINDOWS_HEADERS),
        families: families.leak(),
        records: true,
        constants: true,
    };
    let Some(report) = run(&suite) else { return };
    if !same_toolchain(&suite) {
        return;
    }
    assert_only_known(
        &report,
        &[
            // Macros of the headers that share the name of a function or of a struct tag.
            "Shell_GetCachedImageIndex:",
            "RasGetCountryInfo",
            "field struct tagRASENTRY",
            // A `const` on the typedef itself (`typedef const P PC`) is not modelled.
            "typedef PCAUDIT_POLICY_INFORMATION",
            // <winhttp.h> and <wininet.h> (which this unit includes) both define this record;
            // the name is winhttp's in the data, wininet's functions use `URL_COMPONENTSA` / `W`.
            "field URL_COMPONENTS.",
            "record URL_COMPONENTS:",
            // open-decomp's record tables hold an enum member as its underlying integer.
            "field ASSOCIATIONELEMENT.ac",
            "field DISPLAYCONFIG_",
        ],
    );
    assert!(report.checked > 8000, "only {} declarations were checked", report.checked);
}

#[test]
fn darwin_tables_agree_with_zig_darwin_headers() {
    let mut compiler = vec![zig()];
    compiler.extend(
        "cc -target aarch64-macos -x c -fsyntax-only -ferror-limit=0 -Werror=return-type"
            .split(' ')
            .map(String::from),
    );
    let suite = Suite {
        abi: Abi::DarwinArm64,
        name: "darwin",
        compiler,
        includes: words(DARWIN_HEADERS),
        families: &["c", "posix", "darwin"],
        records: true,
        constants: true,
    };
    let Some(report) = run(&suite) else { return };
    if !same_toolchain(&suite) {
        return;
    }
    // open-decomp's tables model some types more coarsely than C does. None of these changes
    // where a value is passed (the types have the same size and register class).
    assert_only_known(
        &report,
        &[
            // `intmax_t` is listed as the exact-width `int64_t` (`long` vs `long long` here).
            "imaxabs:",
            "strtoimax:",
            "strtoumax:",
            "wcstoimax:",
            "wcstoumax:",
            // `jmp_buf` parameters are listed as `void *`.
            "setjmp:",
            "_setjmp:",
            "sigsetjmp:",
            "longjmp:",
            "_longjmp:",
            "siglongjmp:",
            // `pthread_t` (a pointer on Darwin) is listed as `unsigned long`.
            "pthread_",
            // `volatile` is not modelled.
            "OSAtomic",
            "OSSpinLock",
            "field struct aiocb.",
            // Curated entries with simplified pointer types; the posix table shadows them.
            "snprintf:",
            "pselect:",
            "sigaddset:",
            "sigemptyset:",
            "sigprocmask:",
            // Declared differently by the macOS SDK the tables came from (27) and by zig's (13).
            "malloc_type_zone_malloc_with_options:",
            "malloc_zone_malloc_with_options:",
            // A packed record: the table has its natural alignment.
            "record struct searchstate",
        ],
    );
    assert!(report.checked > 1500, "only {} declarations were checked", report.checked);
}
