// fast-decomp benchmark, Ghidra lane: pre-script. analyzeHeadless runs it after the import and
// before auto-analysis, so the time it writes separates "JVM start + import" from "analysis".
// It records the wall clock (ms since the epoch) and the CPU time of the process tree so far
// (the cgroup's cpu.stat, when the run is in its own cgroup). The class name must equal the file
// name.
//
// Arguments: <mark file>
import ghidra.app.script.GhidraScript;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;

public class FdBenchMark extends GhidraScript {
  @Override
  public void run() throws Exception {
    String[] args = getScriptArgs();
    long now = System.currentTimeMillis();
    Files.writeString(Paths.get(args[0]), now + " " + cpuUsec() + "\n");
  }

  /** usage_usec of the cgroup this process is in, or -1. */
  static long cpuUsec() {
    try {
      String line = Files.readAllLines(Paths.get("/proc/self/cgroup")).get(0);
      Path dir = Paths.get("/sys/fs/cgroup" + line.substring(line.lastIndexOf(':') + 1));
      for (String l : Files.readAllLines(dir.resolve("cpu.stat"))) {
        if (l.startsWith("usage_usec ")) return Long.parseLong(l.substring(11).trim());
      }
    } catch (Exception e) {
      // not in a cgroup v2 hierarchy
    }
    return -1;
  }
}
