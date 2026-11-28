// fast-decomp benchmark, Ghidra lane: post-script. analyzeHeadless runs it after default
// auto-analysis. It decompiles every function of the program with Ghidra's parallel decompiler
// API (ParallelDecompiler, the API of Ghidra's own C/C++ exporter) on N threads, with default
// decompiler options (DecompileOptions read from the program) and the default per-function
// timeout (DecompileOptions.getDefaultTimeout(), 30 s), then times single-threaded decompiles of
// a sample of functions in the same, warm JVM. The class name must equal the file name.
//
// Arguments: <out dir> <mark file> <threads> <candidates file or -> <sample size> <seed> [sample-first]
//   sample-first: time the sample before decompile-all instead of after it (the large inputs: so
//     that the per-function times exist even when decompile-all is stopped by its limits)
//   mark file: written by FdBenchMark.java (ms since the epoch and cgroup CPU usec, after import)
//   candidates file: entry addresses (hex, the file's own virtual addresses, one per line) the
//     other tool found; the sample is drawn from those Ghidra also has a function at.
//
// Output in <out dir>:
//   meta.json      times (ms since the epoch) at the end of import, the end of analysis, the first
//                  text, the end of decompile-all, the sample's start and end; cgroup CPU usec at
//                  the same points (with sample-first, the sample's CPU apart); image bases;
//                  counts; options
//   times.txt      the same times as they happen (a run stopped by its limits has no meta.json)
//   functions.tsv  one line per function: address (the file's virtual address: Ghidra rebases
//                  position-independent ELF images), Ghidra's address, name, namespace, kind of
//                  namespace, thunk, memory block (EXTERNAL: Ghidra's block for imported symbols,
//                  not in the file), body bytes, status (text, failed, timeout), ms, message
//   ghidra.c       every text, each after a line `//@@FDBENCH <address>`
//   classes.tsv    every class namespace: its full name and the number of functions in it
//   sample.tsv     the sample: address, status, ms
//   progress.txt   every 1,000 functions decompiled: ms since the epoch, count, total
//   started.txt    every decompile as it starts: ms since the epoch, address (unbuffered)
//   structures.tsv every structure data type and its defined components, written last (untimed)
//   names.tsv      every function's full name and the source of the name (untimed)
//   vftables.tsv   every `vftable` label, its namespace and the entries of its data (untimed)
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.decompiler.parallel.ParallelDecompiler;
import ghidra.app.script.GhidraScript;
import ghidra.app.util.opinion.ElfLoader;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import ghidra.program.model.listing.Program;
import ghidra.program.model.symbol.Namespace;
import ghidra.program.model.symbol.SymbolType;
import ghidra.util.task.TaskMonitor;
import generic.cache.CachingPool;
import generic.cache.CountingBasicFactory;
import generic.concurrent.GThreadPool;
import generic.concurrent.QCallback;
import java.io.BufferedWriter;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

public class FdBenchDecompile extends GhidraScript {

  private long imageBase;
  private long firstSampleStart;
  private long firstSampleEnd;
  private long originalBase;

  @Override
  public void run() throws Exception {
    long analysisEnd = System.currentTimeMillis();
    long analysisEndCpu = cpuUsec();
    String[] args = getScriptArgs();
    Path out = Paths.get(args[0]);
    String[] mark = Files.readString(Paths.get(args[1])).trim().split(" ");
    int threads = Integer.parseInt(args[2]);
    String candidates = args[3];
    int sampleSize = Integer.parseInt(args[4]);
    String seed = args[5];
    boolean sampleFirst = args.length > 6 && args[6].equals("sample-first");
    Files.createDirectories(out);

    Program program = currentProgram;
    imageBase = program.getImageBase().getOffset();
    Long original = ElfLoader.getElfOriginalImageBase(program);
    boolean elf = String.valueOf(program.getExecutableFormat()).contains("ELF");
    if (original == null && elf) original = 0L;
    originalBase = original == null ? imageBase : original;

    DecompileOptions options = new DecompileOptions();
    options.grabFromProgram(program);
    int timeout = options.getDefaultTimeout();

    List<Function> functions = new ArrayList<>();
    FunctionIterator it = program.getFunctionManager().getFunctions(true);
    while (it.hasNext()) functions.add(it.next());

    try (BufferedWriter w = Files.newBufferedWriter(out.resolve("classes.tsv"), StandardCharsets.UTF_8)) {
      Map<Namespace, Integer> perClass = new HashMap<>();
      for (Function f : functions) {
        Namespace ns = f.getParentNamespace();
        if (ns != null && ns.getSymbol().getSymbolType() == SymbolType.CLASS) perClass.merge(ns, 1, Integer::sum);
      }
      w.write("class\tfunctions\n");
      var classes = program.getSymbolTable().getClassNamespaces();
      while (classes.hasNext()) {
        var cls = classes.next();
        w.write(clean(cls.getName(true)) + "\t" + perClass.getOrDefault(cls, 0) + "\n");
      }
    }

    times(out, "analysis_end_ms", analysisEnd);
    int sampled = 0;
    long sampleCpu = 0;
    AtomicLong firstText = new AtomicLong(0);
    if (sampleFirst) {
      firstSampleStart = System.currentTimeMillis();
      sampleCpu = cpuUsec();
      sampled = sample(out, candidates, functions, options, timeout, sampleSize, seed, firstText);
      firstSampleEnd = System.currentTimeMillis();
      sampleCpu = cpuUsec() - sampleCpu;
      times(out, "sample_end_ms", firstSampleEnd);
    }

    // Decompile all: N threads of the shared pool ParallelDecompiler uses.
    GThreadPool.getSharedThreadPool("Parallel Decompiler").setMaxThreadCount(threads);
    CachingPool<DecompInterface> pool = new CachingPool<>(new Factory(program, options));
    AtomicInteger done = new AtomicInteger(0);
    Map<String, Integer> statusCounts = new HashMap<>();
    long started = System.currentTimeMillis();
    times(out, "decompile_start_ms", started);
    try (BufferedWriter text = Files.newBufferedWriter(out.resolve("ghidra.c"), StandardCharsets.UTF_8);
        BufferedWriter rows = Files.newBufferedWriter(out.resolve("functions.tsv"), StandardCharsets.UTF_8)) {
      rows.write("address\tghidra_address\tname\tnamespace\tnamespace_kind\tthunk\tblock\tbody_bytes\tstatus\tms\tmessage\n");
      QCallback<Function, Object> callback = (function, mon) -> {
        DecompInterface decompiler = pool.get();
        long t0 = System.nanoTime();
        started(out, function);
        DecompileResults result;
        try {
          result = decompiler.decompileFunction(function, timeout, mon);
        } finally {
          pool.release(decompiler);
        }
        double ms = (System.nanoTime() - t0) / 1e6;
        String status;
        String c = null;
        if (result.decompileCompleted() && result.getDecompiledFunction() != null) {
          status = "text";
          c = result.getDecompiledFunction().getC();
        } else if (result.isTimedOut()) {
          status = "timeout";
        } else {
          status = "failed";
        }
        String row = va(function) + "\t0x" + Long.toHexString(function.getEntryPoint().getOffset()) + "\t"
            + clean(function.getName()) + "\t" + clean(namespace(function)) + "\t" + namespaceKind(function) + "\t"
            + (function.isThunk() ? 1 : 0) + "\t" + block(program, function) + "\t" + function.getBody().getNumAddresses() + "\t" + status + "\t"
            + String.format("%.3f", ms) + "\t" + clean(result.getErrorMessage()) + "\n";
        synchronized (this) {
          if (c != null) {
            if (firstText.get() == 0) firstText.set(System.currentTimeMillis());
            text.write("//@@FDBENCH " + va(function) + "\n");
            text.write(c);
          }
          rows.write(row);
          statusCounts.merge(status, 1, Integer::sum);
          int n = done.incrementAndGet();
          // Progress on disk, so that a run stopped by its limits shows how far it got.
          if (n % 1000 == 0) {
            rows.flush();
            text.flush();
            Files.writeString(out.resolve("progress.txt"), System.currentTimeMillis() + " " + n + " " + functions.size() + "\n",
                java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND);
          }
        }
        return null;
      };
      ParallelDecompiler.decompileFunctions(callback, program, functions.iterator(), r -> {}, monitor);
    } finally {
      pool.dispose();
    }
    long allEnd = System.currentTimeMillis();
    long allEndCpu = cpuUsec();
    long allEndPeak = memoryPeak();

    long sampleStart = System.currentTimeMillis();
    if (!sampleFirst) sampled = sample(out, candidates, functions, options, timeout, sampleSize, seed, null);
    long sampleEnd = System.currentTimeMillis();
    if (sampleFirst) {
      sampleStart = firstSampleStart;
      sampleEnd = firstSampleEnd;
    }

    StringBuilder counts = new StringBuilder("{");
    for (var e : statusCounts.entrySet()) {
      if (counts.length() > 1) counts.append(',');
      counts.append('"').append(e.getKey()).append("\":").append(e.getValue());
    }
    counts.append('}');
    Files.writeString(out.resolve("meta.json"), "{"
        + "\"ghidra_version\":\"" + ghidra.framework.Application.getApplicationVersion() + "\""
        + ",\"java_version\":\"" + System.getProperty("java.version") + "\""
        + ",\"max_heap_bytes\":" + Runtime.getRuntime().maxMemory()
        + ",\"import_end_ms\":" + mark[0]
        + ",\"import_end_cpu_usec\":" + (mark.length > 1 ? mark[1] : "-1")
        + ",\"analysis_end_ms\":" + analysisEnd
        + ",\"analysis_end_cpu_usec\":" + analysisEndCpu
        + ",\"decompile_start_ms\":" + started
        + ",\"first_text_ms\":" + firstText.get()
        + ",\"decompile_end_ms\":" + allEnd
        + ",\"decompile_end_cpu_usec\":" + allEndCpu
        + ",\"decompile_end_memory_peak\":" + allEndPeak
        + ",\"sample_first\":" + sampleFirst
        + ",\"sample_cpu_usec\":" + sampleCpu
        + ",\"sample_start_ms\":" + sampleStart
        + ",\"sample_end_ms\":" + sampleEnd
        + ",\"sampled\":" + sampled
        + ",\"functions\":" + functions.size()
        + ",\"status\":" + counts
        + ",\"threads\":" + threads
        + ",\"timeout_s\":" + timeout
        + ",\"image_base\":\"0x" + Long.toHexString(imageBase) + "\""
        + ",\"original_image_base\":\"0x" + Long.toHexString(originalBase) + "\""
        + ",\"format\":\"" + clean(String.valueOf(program.getExecutableFormat())) + "\""
        + ",\"language\":\"" + program.getLanguageID() + "\""
        + ",\"compiler\":\"" + program.getCompilerSpec().getCompilerSpecID() + "\""
        + "}\n");
    println("fdbench: decompiled " + functions.size() + " functions " + counts + ", sample " + sampled);
    structures(out, program);
    symbols(out, program, functions);
  }

  /** names.tsv: every function's entry, full name and the source of its name (DEFAULT, ANALYSIS,
   *  IMPORTED, USER_DEFINED); vftables.tsv: every label named `vftable` (or `vftable_...`), its
   *  namespace, and the number of 8-byte entries of the data Ghidra defined there (0 without
   *  data). Both written last (untimed). */
  private void symbols(Path out, Program program, List<Function> functions) throws IOException {
    try (BufferedWriter w = Files.newBufferedWriter(out.resolve("names.tsv"), StandardCharsets.UTF_8)) {
      w.write("address\tname\tsource\n");
      for (Function f : functions) {
        w.write(va(f) + "\t" + clean(f.getName(true)) + "\t" + f.getSymbol().getSource() + "\n");
      }
    }
    try (BufferedWriter w = Files.newBufferedWriter(out.resolve("vftables.tsv"), StandardCharsets.UTF_8)) {
      w.write("address\tnamespace\tname\tentries\n");
      var it = program.getSymbolTable().getAllSymbols(true);
      while (it.hasNext()) {
        var s = it.next();
        if (!s.getName().startsWith("vftable")) continue;
        var data = program.getListing().getDataAt(s.getAddress());
        int entries = data == null ? 0 : data.getLength() / 8;
        long a = s.getAddress().getOffset() - imageBase + originalBase;
        w.write("0x" + Long.toHexString(a) + "\t" + clean(s.getParentNamespace().getName(true)) + "\t"
            + clean(s.getName()) + "\t" + entries + "\n");
      }
    }
  }

  /** structures.tsv: every structure of the program's data types after the analysis (not timed:
   *  written after meta.json), one line per defined component: the structure's path, its length,
   *  the component's offset, length, field name and type. A structure without components has one
   *  line with empty component columns. */
  private static void structures(Path out, Program program) throws IOException {
    try (BufferedWriter w = Files.newBufferedWriter(out.resolve("structures.tsv"), StandardCharsets.UTF_8)) {
      w.write("structure\tlength\toffset\tfield_length\tfield\ttype\n");
      var it = program.getDataTypeManager().getAllStructures();
      while (it.hasNext()) {
        var s = it.next();
        String head = clean(s.getPathName()) + "\t" + s.getLength() + "\t";
        var comps = s.getDefinedComponents();
        if (comps.length == 0) w.write(head + "\t\t\t\n");
        for (var c : comps) {
          w.write(head + c.getOffset() + "\t" + c.getLength() + "\t" + clean(c.getFieldName()) + "\t"
              + clean(c.getDataType().getPathName()) + "\n");
        }
      }
    }
  }

  /** Single-threaded decompiles of the sample in this JVM; sample.tsv is written line by line.
   *  `firstText`, when given and still 0, gets the time of the first text. */
  private int sample(Path out, String candidates, List<Function> functions, DecompileOptions options, int timeout,
      int sampleSize, String seed, AtomicLong firstText) throws Exception {
    int sampled = 0;
    if (!candidates.equals("-")) {
      Map<Long, Function> byVa = new HashMap<>();
      for (Function f : functions) byVa.put(Long.parseUnsignedLong(va(f).substring(2), 16), f);
      Set<Long> wanted = new HashSet<>();
      for (String line : Files.readAllLines(Paths.get(candidates))) {
        line = line.trim();
        if (line.isEmpty()) continue;
        wanted.add(Long.parseUnsignedLong(line.startsWith("0x") ? line.substring(2) : line, 16));
      }
      List<Long> common = new ArrayList<>();
      for (Long a : wanted) if (byVa.containsKey(a)) common.add(a);
      // Deterministic draw: the addresses with the smallest SHA-256 of "<seed>:0x<hex>".
      Map<Long, String> key = new HashMap<>();
      for (Long a : common) key.put(a, sha256(seed + ":0x" + Long.toHexString(a)));
      common.sort(Comparator.comparing(key::get));
      List<Long> sample = common.subList(0, Math.min(sampleSize, common.size()));
      DecompInterface single = new DecompInterface();
      single.setOptions(options);
      single.toggleCCode(true);
      single.toggleSyntaxTree(true);
      single.setSimplificationStyle("decompile");
      single.openProgram(currentProgram);
      try (BufferedWriter w = Files.newBufferedWriter(out.resolve("sample.tsv"), StandardCharsets.UTF_8)) {
        w.write("address\tstatus\tms\n");
        // One decompile outside the sample starts the decompiler process.
        if (!functions.isEmpty()) single.decompileFunction(functions.get(0), timeout, monitor);
        for (Long a : sample) {
          Function f = byVa.get(a);
          long t0 = System.nanoTime();
          DecompileResults r = single.decompileFunction(f, timeout, monitor);
          double ms = (System.nanoTime() - t0) / 1e6;
          String status = r.decompileCompleted() && r.getDecompiledFunction() != null ? "text" : (r.isTimedOut() ? "timeout" : "failed");
          if (firstText != null && firstText.get() == 0 && status.equals("text")) firstText.set(System.currentTimeMillis());
          w.write("0x" + Long.toHexString(a) + "\t" + status + "\t" + String.format("%.3f", ms) + "\n");
          w.flush();
          sampled++;
        }
      } finally {
        single.dispose();
      }
    }
    return sampled;
  }


  /** Appends "key value" to times.txt (unbuffered): the times of a run that is killed later. */
  private static void times(Path out, String key, long value) throws IOException {
    Files.writeString(out.resolve("times.txt"), key + " " + value + "\n",
        java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND);
  }

  /** Appends "ms-since-epoch address" to started.txt, unbuffered: when the run is killed, the
   *  functions started and not in functions.tsv are the ones in flight. */
  private synchronized void started(Path out, Function f) throws IOException {
    Files.writeString(out.resolve("started.txt"), System.currentTimeMillis() + " " + va(f) + "\n",
        java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND);
  }

  /** The function's entry as a virtual address of the file (Ghidra rebases PIE ELF images). */
  private String va(Function f) {
    return "0x" + Long.toHexString(f.getEntryPoint().getOffset() - imageBase + originalBase);
  }

  private static String block(Program program, Function f) {
    var b = program.getMemory().getBlock(f.getEntryPoint());
    return b == null ? "-" : clean(b.getName());
  }

  private static String namespace(Function f) {
    Namespace ns = f.getParentNamespace();
    return ns == null || ns.isGlobal() ? "" : ns.getName(true);
  }

  private static String namespaceKind(Function f) {
    Namespace ns = f.getParentNamespace();
    if (ns == null || ns.isGlobal()) return "global";
    SymbolType t = ns.getSymbol().getSymbolType();
    if (t == SymbolType.CLASS) return "class";
    if (t == SymbolType.LIBRARY) return "library";
    return "namespace";
  }

  private static String clean(String s) {
    if (s == null) return "";
    return s.replace('\t', ' ').replace('\n', ' ').replace('\r', ' ');
  }

  private static String sha256(String s) throws Exception {
    byte[] d = MessageDigest.getInstance("SHA-256").digest(s.getBytes(StandardCharsets.UTF_8));
    StringBuilder b = new StringBuilder();
    for (byte x : d) b.append(String.format("%02x", x));
    return b.toString();
  }

  private static Path cgroup() throws IOException {
    String line = Files.readAllLines(Paths.get("/proc/self/cgroup")).get(0);
    return Paths.get("/sys/fs/cgroup" + line.substring(line.lastIndexOf(':') + 1));
  }

  /** usage_usec of the cgroup this process is in, or -1. */
  private static long cpuUsec() {
    try {
      for (String l : Files.readAllLines(cgroup().resolve("cpu.stat"))) {
        if (l.startsWith("usage_usec ")) return Long.parseLong(l.substring(11).trim());
      }
    } catch (Exception e) {
      // not in a cgroup v2 hierarchy
    }
    return -1;
  }

  /** memory.peak of the cgroup this process is in, or -1. */
  private static long memoryPeak() {
    try {
      return Long.parseLong(Files.readString(cgroup().resolve("memory.peak")).trim());
    } catch (Exception e) {
      return -1;
    }
  }

  /** One decompiler per thread, configured as Ghidra's C/C++ exporter configures them. */
  private static class Factory extends CountingBasicFactory<DecompInterface> {
    private final Program program;
    private final DecompileOptions options;

    Factory(Program program, DecompileOptions options) {
      this.program = program;
      this.options = options;
    }

    @Override
    public DecompInterface doCreate(int itemNumber) throws IOException {
      DecompInterface d = new DecompInterface();
      d.setOptions(options);
      d.toggleCCode(true);
      d.toggleSyntaxTree(true);
      d.setSimplificationStyle("decompile");
      d.openProgram(program);
      return d;
    }

    @Override
    public void doDispose(DecompInterface d) {
      d.dispose();
    }
  }
}
