// fast-decomp benchmark, Ghidra lane: optional pre-script for a labelled variant run. It sets one
// auto-analysis option before analysis starts (Ghidra's documented scripting API,
// GhidraScript.setAnalysisOption), e.g. "Decompiler Parameter ID" "true", which is off by
// default. The default runs do not use it. The class name must equal the file name.
//
// Arguments: <option name> <value>
import ghidra.app.script.GhidraScript;

public class FdBenchOption extends GhidraScript {
  @Override
  public void run() throws Exception {
    String[] args = getScriptArgs();
    setAnalysisOption(currentProgram, args[0], args[1]);
    println("fdbench: analysis option '" + args[0] + "' = " + getCurrentAnalysisOptionsAndValues(currentProgram).get(args[0]));
  }
}
