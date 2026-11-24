// fast-decomp benchmark, Ghidra lane: post-script that says, for each given function start that
// Ghidra's default analysis made no function of, what Ghidra has there: an instruction or not,
// a function containing the address or not, and how many references to the address. The class
// name must equal the file name.
//
// Arguments: <starts file> <out file>
//   starts file: one address per line, the file's virtual address (Ghidra rebases PIE ELF images)
//   out file: address, instruction (1/0), containing function (its entry, or -), references
import ghidra.app.script.GhidraScript;
import ghidra.app.util.opinion.ElfLoader;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.List;

public class FdBenchMissed extends GhidraScript {
  @Override
  public void run() throws Exception {
    String[] args = getScriptArgs();
    long imageBase = currentProgram.getImageBase().getOffset();
    Long original = ElfLoader.getElfOriginalImageBase(currentProgram);
    boolean elf = String.valueOf(currentProgram.getExecutableFormat()).contains("ELF");
    if (original == null && elf) original = 0L;
    long originalBase = original == null ? imageBase : original;
    StringBuilder out = new StringBuilder("address\tinstruction\tcontaining_function\treferences\n");
    List<String> lines = Files.readAllLines(Paths.get(args[0]));
    for (String line : lines) {
      line = line.trim();
      if (line.isEmpty()) continue;
      long va = Long.parseUnsignedLong(line.replaceFirst("^0x", ""), 16);
      Address a = toAddr(va - originalBase + imageBase);
      boolean insn = getInstructionAt(a) != null;
      Function f = getFunctionContaining(a);
      int refs = getReferencesTo(a).length;
      out.append(line).append('\t').append(insn ? 1 : 0).append('\t')
          .append(f == null ? "-" : "0x" + Long.toHexString(f.getEntryPoint().getOffset() - imageBase + originalBase))
          .append('\t').append(refs).append('\n');
    }
    Files.writeString(Paths.get(args[1]), out.toString());
  }
}
