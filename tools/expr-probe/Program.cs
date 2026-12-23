using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using GitHub.DistributedTask.Expressions2;
using GitHub.DistributedTask.Expressions2.Sdk;
using GitHub.DistributedTask.ObjectTemplating.Tokens;
using GitHub.DistributedTask.Pipelines.ContextData;
using GitHub.Services.WebApi;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Runs expression cases through the actions/runner Expressions2 parser and
// evaluator and prints one JSON line per case.
//
//   Test <context.json> <cases.tsv> [maxMemory]
//   Test tokens <tokens.tsv>
//   Test encode|mask <file>                        see MaskProbe.cs
//   Test words                                     the word characters of \b
//   Test ampersand                                 the code points that change IndexOf("&+")
//   Test search-corpus <ranges> full|sample <count>  IndexOf and LastIndexOf results
//   Test upload                                    see UploadProbe.cs
//   Test feed <cases.jsonl>                        see FeedProbe.cs
//   Test lower                                     what ToLowerInvariant changes
//   Test upper                                     what ToUpperInvariant changes
//   Test output <cases.jsonl>                      see OutputProbe.cs
//   Test template <context.json> <cases.jsonl>     see TemplateProbe.cs
//   Test event <cases.tsv>                         see EventProbe.cs
//   Test trace <context.json> <cases.tsv> <maxMemory>  the trace lines of each case
//   Test template-trace <context.json> <cases.jsonl>   see TemplateProbe.cs
//
// A case line is "<job status>\t<expression as a JSON string>".
public static class Program
{
    private static readonly Dictionary<string, Action<string[]>> Modes = new()
    {
        ["encode"] = args => MaskProbe.Encode(args[1]),
        ["search-corpus"] = args =>
            MaskProbe.SearchCorpus(args[1], args[2], int.Parse(args[3], CultureInfo.InvariantCulture)),
        ["ampersand"] = _ => MaskProbe.AmpersandSearch(),
        ["words"] = _ => MaskProbe.WordCharacters(),
        ["class"] = args => MaskProbe.ClassCharacters(args[1]),
        ["mask"] = args => MaskProbe.Mask(args[1]),
        ["upload"] = _ => UploadProbe.Run(),
        ["feed"] = args => FeedProbe.Run(args[1]),
        ["tokens"] = args => PrintTokens(args[1]),
        ["lower"] = _ => LowerInvariant(),
        ["upper"] = _ => UpperInvariant(),
        ["output"] = args => OutputProbe.Run(args[1]),
        ["which"] = args => WhichProbe.Run(args[1]),
        ["template"] = args => TemplateProbe.Run(args[1], args[2]),
        ["event"] = args => EventProbe.Run(args[1]),
        ["format"] = args => FormatProbe.Run(args[1]),
        ["trace"] = args => TraceExpressions(args[1], args[2], args[3]),
        ["template-trace"] = args => TemplateProbe.Trace(args[1], args[2]),
    };

    public static int Main(string[] args)
    {
        if (Modes.TryGetValue(args[0], out var mode))
        {
            mode(args);
            return 0;
        }
        RunExpressions(args);
        return 0;
    }

    private static void PrintTokens(string path)
    {
        foreach (var line in File.ReadAllLines(path).Where(x => x.Length > 0))
        {
            Console.WriteLine(ReadToken(line));
        }
    }

    // Prints every Unicode scalar value that string.ToLowerInvariant changes,
    // as "code point;lowered code points" in hexadecimal. The runner hashes
    // the lowered .runner text for its container label (IOUtil.GetSha256Hash).
    private static void LowerInvariant()
    {
        Console.WriteLine("# string.ToLowerInvariant of each Unicode scalar value it changes.");
        Console.WriteLine("# Recorded by tools/expr-probe (Test lower) in the .NET SDK image of run.sh.");
        Console.WriteLine("# Format: code point;lowered code points (hexadecimal).");
        for (var point = 0; point <= 0x10FFFF; point++)
        {
            if (point >= 0xD800 && point <= 0xDFFF)
            {
                continue;
            }
            var text = char.ConvertFromUtf32(point);
            var lowered = text.ToLowerInvariant();
            if (lowered != text)
            {
                var points = lowered.EnumerateRunes().Select(rune => rune.Value.ToString("X4", CultureInfo.InvariantCulture));
                Console.WriteLine($"{point:X4};{string.Join(" ", points)}");
            }
        }
    }

    // Prints every Unicode scalar value that string.ToUpperInvariant changes,
    // as "code point;uppered code points" in hexadecimal. The runner names
    // the GITHUB_ and RUNNER_ variables of a step with the upper-cased
    // context key (GitHubContext.cs, RunnerContext.cs).
    private static void UpperInvariant()
    {
        Console.WriteLine("# string.ToUpperInvariant of each Unicode scalar value it changes.");
        Console.WriteLine("# Recorded by tools/expr-probe (Test upper) in the .NET SDK image of run.sh.");
        Console.WriteLine("# Format: code point;uppered code points (hexadecimal).");
        for (var point = 0; point <= 0x10FFFF; point++)
        {
            if (point >= 0xD800 && point <= 0xDFFF)
            {
                continue;
            }
            var text = char.ConvertFromUtf32(point);
            var uppered = text.ToUpperInvariant();
            if (uppered != text)
            {
                var points = uppered.EnumerateRunes().Select(rune => rune.Value.ToString("X4", CultureInfo.InvariantCulture));
                Console.WriteLine($"{point:X4};{string.Join(" ", points)}");
            }
        }
    }

    // A ".typed.json" file holds context data in the job message form ({"t":..}).
    private static DictionaryContextData ReadContext(string path)
    {
        return path.EndsWith(".typed.json", StringComparison.Ordinal)
            ? JsonUtility.FromString<PipelineContextData>(File.ReadAllText(path)) as DictionaryContextData
            : JObject.Parse(File.ReadAllText(path)).ToPipelineContextData() as DictionaryContextData;
    }

    // Prints the lines the evaluator writes to its trace for each case.
    private static void TraceExpressions(string contextPath, string casesPath, string maxMemory)
    {
        var probe = new Probe(ReadContext(contextPath), Int32.Parse(maxMemory, CultureInfo.InvariantCulture));
        foreach (var line in File.ReadAllLines(casesPath).Where(x => x.Length > 0))
        {
            var tab = line.IndexOf('\t');
            var expression = JsonConvert.DeserializeObject<string>(line.Substring(tab + 1));
            var trace = new TraceLines();
            probe.Run(line.Substring(0, tab), expression, trace);
            var output = new JObject { ["expression"] = expression, ["trace"] = new JArray(trace.Lines) };
            Console.WriteLine(output.ToString(Formatting.None));
        }
    }

    private static void RunExpressions(string[] args)
    {
        var context = ReadContext(args[0]);
        var withMemory = args.Length > 2;
        var maxMemory = withMemory ? Int32.Parse(args[2], CultureInfo.InvariantCulture) : 0;
        var probe = new Probe(context, maxMemory);
        foreach (var line in File.ReadAllLines(args[1]).Where(x => x.Length > 0))
        {
            var tab = line.IndexOf('\t');
            var expression = JsonConvert.DeserializeObject<string>(line.Substring(tab + 1));
            var output = probe.Run(line.Substring(0, tab), expression);
            output["expression"] = expression;
            Console.WriteLine(output.ToString(Formatting.None));
        }

        // The generated cases run only without a memory argument.
        if (!withMemory)
        {
            foreach (var (name, expression) in Generated())
            {
                var output = probe.Run("Success", expression);
                output["generated"] = name;
                Console.WriteLine(output.ToString(Formatting.None));
            }
        }
    }

    // Long cases are rebuilt by name in the Rust test instead of being stored.
    private static IEnumerable<(string, string)> Generated()
    {
        yield return ("not-49", new string('!', 49) + "true");
        yield return ("not-50", new string('!', 50) + "true");
        yield return ("dereference-49", "github" + string.Concat(Enumerable.Repeat(".a", 49)));
        yield return ("dereference-50", "github" + string.Concat(Enumerable.Repeat(".a", 50)));
        yield return ("string-21000", "'" + new string('x', 20998) + "'");
        yield return ("string-21001", "'" + new string('x', 20999) + "'");
        yield return ("surrogate-string-21000", "'" + string.Concat(Enumerable.Repeat("\U00010400", 10499)) + "'");
        yield return ("surrogate-string-21002", "'" + string.Concat(Enumerable.Repeat("\U00010400", 10500)) + "'");
        yield return ("not-20996", new string('!', 20996) + "true");
        yield return ("dereference-10497", "github" + string.Concat(Enumerable.Repeat(".a", 10497)));
        yield return ("groups-60", new string('(', 60) + "true" + new string(')', 60));
        yield return ("and-groups-60", string.Concat(Enumerable.Repeat("(1 && ", 60)) + "1" + new string(')', 60));
        yield return ("not-groups-49", string.Concat(Enumerable.Repeat("!(", 49)) + "true" + new string(')', 49));
        yield return ("not-groups-50", string.Concat(Enumerable.Repeat("!(", 50)) + "true" + new string(')', 50));
        yield return ("format-49", string.Concat(Enumerable.Repeat("format('{0}', ", 49)) + "1" + new string(')', 49));
        yield return ("format-50", string.Concat(Enumerable.Repeat("format('{0}', ", 50)) + "1" + new string(')', 50));
        yield return ("not-60-then-and", new string('!', 60) + "true &&");
    }

    private static string ReadToken(string line)
    {
        var tab = line.IndexOf('\t');
        var kind = line.Substring(0, tab);
        var json = line.Substring(tab + 1);
        var output = new JObject { ["kind"] = kind, ["json"] = json };
        try
        {
            if (kind == "template")
            {
                var token = JsonUtility.FromString<TemplateToken>(json);
                output["type"] = token?.Type.ToString() ?? "null";
                output["value"] = token is LiteralToken literal ? literal.ToString() : null;
                // The position members, printed only when one is set, so the
                // lines of tokens without them stay as recorded.
                if (token?.FileId != null || token?.Line != null || token?.Column != null)
                {
                    output["file"] = token.FileId;
                    output["line"] = token.Line;
                    output["col"] = token.Column;
                }
            }
            else
            {
                var data = JsonUtility.FromString<PipelineContextData>(json);
                output["type"] = data?.Type.ToString() ?? "null";
                output["value"] = data?.ToJToken();
            }
        }
        catch (Exception ex)
        {
            output["error"] = ex.GetType().Name;
            output["message"] = ex.Message;
        }
        return output.ToString(Formatting.None);
    }
}

public sealed class Probe
{
    public Probe(DictionaryContextData context, int maxMemory)
    {
        m_context = context;
        m_maxMemory = maxMemory;
        m_names = context.Select(pair => (INamedValueInfo)new NamedValueInfo<ContextValue>(pair.Key)).ToList();
    }

    public JObject Run(string status, string expression, TraceLines trace = null)
    {
        var output = new JObject { ["status"] = status };
        try
        {
            var tree = new ExpressionParser().CreateTree(expression, null, m_names, s_functions);
            if (tree == null)
            {
                output["tree"] = "null";
                return output;
            }
            var state = new State { Context = m_context, JobStatus = status };
            var options = new EvaluationOptions { MaxMemory = m_maxMemory };
            var result = tree.Evaluate(trace, null, state, options);
            output["kind"] = result.Kind.ToString();
            output["string"] = result.ConvertToString();
            output["truthy"] = result.IsTruthy;
            if (result.Kind == ValueKind.Number)
            {
                output["number"] = ((double)result.Value).ToString("R", CultureInfo.InvariantCulture);
            }
        }
        catch (Exception ex)
        {
            output["error"] = ex.GetType().Name;
            output["message"] = ex.Message;
            if (ex is ParseException parse)
            {
                output["parseKind"] = parse.Kind.ToString();
            }
        }
        return output;
    }

    // The runner's step condition functions (Runner.Worker/Expressions).
    private static readonly List<IFunctionInfo> s_functions = new List<IFunctionInfo>
    {
        new FunctionInfo<Status>("always", 0, 0),
        new FunctionInfo<Status>("cancelled", 0, 0),
        new FunctionInfo<Status>("failure", 0, 0),
        new FunctionInfo<Status>("success", 0, 0),
    };

    private readonly DictionaryContextData m_context;
    private readonly int m_maxMemory;
    private readonly List<INamedValueInfo> m_names;
}

// Keeps the lines of an evaluation in their order.
public sealed class TraceLines : GitHub.DistributedTask.Expressions2.ITraceWriter
{
    public List<string> Lines { get; } = new List<string>();

    public void Info(string message) => Lines.Add(message);

    public void Verbose(string message) => Lines.Add(message);
}

public sealed class State
{
    public DictionaryContextData Context;
    public string JobStatus;
}

// Ported from ObjectTemplating/ContextValueNode.cs: the runner reads
// TemplateContext.ExpressionValues, a dictionary with an OrdinalIgnoreCase
// comparer; DictionaryContextData.TryGetValue uses the same comparer.
public sealed class ContextValue : NamedValue
{
    protected override object EvaluateCore(EvaluationContext context, out ResultMemory resultMemory)
    {
        resultMemory = null;
        var state = (State)context.State;
        return state.Context.TryGetValue(Name, out var value) ? value : null;
    }
}

// Ported from Runner.Worker/Expressions/{Always,Cancelled,Failure,Success}Function.cs
// for a step outside a composite action: the job status, Success when unset.
public sealed class Status : Function
{
    protected override object EvaluateCore(EvaluationContext context, out ResultMemory resultMemory)
    {
        resultMemory = null;
        var status = ((State)context.State).JobStatus;
        switch (Name.ToLowerInvariant())
        {
            case "always": return true;
            case "success": return status == "Success";
            case "failure": return status == "Failure";
            default: return status == "Cancelled";
        }
    }
}
