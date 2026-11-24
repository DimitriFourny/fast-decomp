// fast-decomp benchmark, Ghidra lane: post-script for one function of a program imported with
// `-noanalysis` (for an input whose auto-analysis did not complete). It disassembles at the
// address, creates the function there when Ghidra has none, decompiles it with default options
// and writes the C text. The class name must equal the file name.
//
// Arguments: <address (hex)> <out file>
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import java.nio.file.Files;
import java.nio.file.Paths;

public class FdBenchOne extends GhidraScript {
  @Override
  public void run() throws Exception {
    String[] args = getScriptArgs();
    Address entry = toAddr(Long.parseUnsignedLong(args[0].replaceFirst("^0x", ""), 16));
    Function f = getFunctionAt(entry);
    if (f == null) {
      disassemble(entry);
      f = createFunction(entry, null);
    }
    DecompileOptions options = new DecompileOptions();
    options.grabFromProgram(currentProgram);
    DecompInterface ifc = new DecompInterface();
    ifc.setOptions(options);
    ifc.toggleCCode(true);
    ifc.toggleSyntaxTree(true);
    ifc.setSimplificationStyle("decompile");
    ifc.openProgram(currentProgram);
    try {
      DecompileResults r = ifc.decompileFunction(f, options.getDefaultTimeout(), monitor);
      String c = r.decompileCompleted() ? r.getDecompiledFunction().getC() : "/* failed: " + r.getErrorMessage() + " */";
      Files.writeString(Paths.get(args[1]), c);
    } finally {
      ifc.dispose();
    }
  }
}
