using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using GitHub.DistributedTask.Expressions2;
using GitHub.DistributedTask.Expressions2.Sdk;
using GitHub.DistributedTask.ObjectTemplating;
using GitHub.DistributedTask.ObjectTemplating.Tokens;
using GitHub.DistributedTask.Pipelines.ContextData;
using GitHub.DistributedTask.Pipelines.ObjectTemplating;
using GitHub.Services.WebApi;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Runs template cases through the runner's legacy PipelineTemplateEvaluator
// (ExecutionContext.ToPipelineTemplateEvaluator) with the real workflow
// schema and prints one JSON line per case.
//
//   Test template <context.json> <cases.jsonl>
//
// A case line: {"name", "method", "token", optional "status" (the job
// status the status functions see, default Success), optional "files" (the
// job message file table), optional "functions": "none" (no registered
// functions, as at the job level), optional "max" (MaxResultSize), optional
// "search": "max" (prints the least MaxResultSize the case passes with)}.
// The methods are the evaluator's: env, if, with, name, continue, defaults.
public static class TemplateProbe
{
    public static void Run(string contextPath, string casesPath)
    {
        var context = JsonUtility.FromString<PipelineContextData>(File.ReadAllText(contextPath)) as DictionaryContextData;
        foreach (var line in File.ReadAllLines(casesPath).Where(x => x.Length > 0))
        {
            var input = JObject.Parse(line);
            var output = new JObject { ["name"] = input["name"], ["method"] = input["method"] };
            if ((string)input["search"] == "max")
            {
                output["leastMax"] = LeastMax(context, input);
            }
            else
            {
                Evaluate(context, input, (int?)input["max"] ?? 10 * 1024 * 1024, output);
            }
            Console.WriteLine(output.ToString(Formatting.None));
        }

        foreach (var (name, method, build) in Generated())
        {
            var output = new JObject { ["generated"] = name, ["method"] = method };
            var input = new JObject { ["method"] = method };
            Evaluate(context, input, 10 * 1024 * 1024, output, build());
            Console.WriteLine(output.ToString(Formatting.None));
        }
        ContextCases();

        foreach (var (name, method, limit, build) in Searches())
        {
            var output = new JObject { ["search"] = name, ["method"] = method };
            output["most"] = MostItems(context, method, limit, build);
            Console.WriteLine(output.ToString(Formatting.None));
        }
    }

    //   Test template-trace <context.json> <cases.jsonl>
    //
    // Prints the debug lines the runner writes for each case: a condition
    // traces through ConditionTraceWriter.cs, every other template through
    // the TemplateTraceWriter of ExecutionContext.cs, with
    // DistributedTask.LogTemplateErrorsAsDebugMessages on as GitHub sends it.
    // "changed" holds the message of a case whose trace writer failed and so
    // changed the result.
    public static void Trace(string contextPath, string casesPath)
    {
        var context = JsonUtility.FromString<PipelineContextData>(File.ReadAllText(contextPath)) as DictionaryContextData;
        foreach (var line in File.ReadAllLines(casesPath).Where(x => x.Length > 0))
        {
            var input = JObject.Parse(line);
            if ((string)input["search"] == "max")
            {
                continue;
            }
            var max = (int?)input["max"] ?? 10 * 1024 * 1024;
            var plain = new JObject();
            Evaluate(context, input, max, plain);
            var traced = new JObject();
            var trace = new DebugLines((string)input["method"] == "if");
            Evaluate(context, input, max, traced, null, trace);
            var output = new JObject { ["name"] = input["name"], ["trace"] = new JArray(trace.Lines) };
            if ((string)plain["message"] != (string)traced["message"])
            {
                output["changed"] = traced["message"];
            }
            Console.WriteLine(output.ToString(Formatting.None));
        }
    }

    // The least MaxResultSize the case evaluates without an error.
    private static int LeastMax(DictionaryContextData context, JObject input)
    {
        int low = 0, high = 1 << 20;
        while (low < high)
        {
            var middle = low + (high - low) / 2;
            if (Passes(context, input, middle, null))
            {
                high = middle;
            }
            else
            {
                low = middle + 1;
            }
        }
        return low;
    }

    // The largest item count the built token passes with, up to limit.
    private static int MostItems(DictionaryContextData context, string method, int limit, Func<int, TemplateToken> build)
    {
        var input = new JObject { ["method"] = method };
        int low = 0, high = limit;
        while (low < high)
        {
            var middle = low + (high - low + 1) / 2;
            if (Passes(context, input, int.MaxValue, build(middle)))
            {
                low = middle;
            }
            else
            {
                high = middle - 1;
            }
        }
        return low;
    }

    private static bool Passes(DictionaryContextData context, JObject input, int max, TemplateToken token)
    {
        var output = new JObject();
        Evaluate(context, input, max, output, token);
        return output["error"] == null;
    }

    private static void Evaluate(
        DictionaryContextData context,
        JObject input,
        int max,
        JObject output,
        TemplateToken token = null,
        GitHub.DistributedTask.ObjectTemplating.ITraceWriter trace = null)
    {
        try
        {
            token ??= JsonUtility.FromString<TemplateToken>(input["token"].ToString(Formatting.None));
            var files = input["files"]?.ToObject<List<string>>() ?? new List<string> { ".github/workflows/test.yml" };
            var evaluator = new PipelineTemplateEvaluator(trace ?? new NoTrace(), PipelineTemplateSchemaFactory.GetSchema(), files)
            {
                MaxErrorMessageLength = int.MaxValue,
                MaxResultSize = max,
            };
            // "none" is the job context of JobExtension.cs, which registers no
            // function, so the evaluator adds them as NoOperation.
            var functions = (string)input["functions"] == "none" ? new List<IFunctionInfo>() : StepFunctions();
            var status = (string)input["status"] ?? "Success";
            var state = new[] { new KeyValuePair<string, object>("IExecutionContext", status) };
            output["result"] = (string)input["method"] switch
            {
                "env" => Pairs(evaluator.EvaluateStepEnvironment(token, context, functions, StringComparer.Ordinal)),
                "if" => evaluator.EvaluateStepIf(token, context, functions, state),
                "with" => Pairs(evaluator.EvaluateStepInputs(token, context, functions)),
                "name" => evaluator.EvaluateStepDisplayName(token, context, functions),
                "continue" => evaluator.EvaluateStepContinueOnError(token, context, functions),
                "defaults" => Pairs(evaluator.EvaluateJobDefaultsRun(token, context, functions)),
                _ => throw new ArgumentException("unknown method"),
            };
        }
        catch (Exception ex)
        {
            output.Remove("result");
            output["error"] = ex.GetType().Name;
            output["message"] = ex.Message;
            if (ex is TemplateValidationException validation)
            {
                output["errors"] = new JArray(validation.Errors.Select(e => e.Message));
            }
        }
    }

    private static JToken Pairs(Dictionary<string, string> result)
    {
        return result == null ? JValue.CreateNull() : new JArray(result.Select(p => new JArray(p.Key, p.Value)));
    }

    // The functions StepsRunner.cs registers before it evaluates a step.
    private static List<IFunctionInfo> StepFunctions()
    {
        return new List<IFunctionInfo>
        {
            new FunctionInfo<StepStatus>("always", 0, 0),
            new FunctionInfo<StepStatus>("cancelled", 0, 0),
            new FunctionInfo<StepStatus>("failure", 0, 0),
            new FunctionInfo<StepStatus>("success", 0, 0),
            new FunctionInfo<NoHashFiles>("hashFiles", 1, byte.MaxValue),
        };
    }

    // Long cases are rebuilt by name in the Rust test instead of being stored.
    private static IEnumerable<(string, string, Func<TemplateToken>)> Generated()
    {
        yield return ("if-sequence-depth-49", "if", () => Nested(49));
        yield return ("if-sequence-depth-50", "if", () => Nested(50));
        yield return ("if-sequence-depth-51", "if", () => Nested(51));
        // One item past the most TemplateMemory.IncrementEvents lets through,
        // so its message is recorded. Null items stay under the default
        // MaxResultSize; the env pairs pass it first.
        yield return ("if-null-items-past-limit", "if", () => NullItems(333332));
        yield return ("env-pairs-past-limit", "env", () => EnvPairs(249998));
        // Negative zero as a NumberToken built in code, read by JsonUtility
        // and read by StringUtil (the job message path), so the text of each
        // step is known.
        yield return ("env-negative-zero-token", "env", () => NegativeZero());
        yield return ("env-negative-zero-json", "env", () => JsonUtility.FromString<TemplateToken>(NegativeZeroJson));
        yield return ("env-negative-zero-job", "env", () => GitHub.Runner.Sdk.StringUtil.ConvertFromJson<TemplateToken>(NegativeZeroJson));
        // A bare JSON number is read as a NumberToken by its own converter path.
        yield return ("env-negative-zero-bare-job", "env", () => GitHub.Runner.Sdk.StringUtil.ConvertFromJson<TemplateToken>(NegativeZeroBareJson));
    }

    // Formats each message as the two trace writers do and keeps it.
    private sealed class DebugLines : GitHub.DistributedTask.ObjectTemplating.ITraceWriter
    {
        public DebugLines(bool condition)
        {
            m_condition = condition;
        }

        public List<string> Lines { get; } = new List<string>();

        public void Error(string format, params object[] args) => Add(format, args);

        public void Info(string format, params object[] args) => Add(format, args);

        public void Verbose(string format, params object[] args) => Add(format, args);

        private void Add(string format, object[] args)
        {
            Lines.Add(m_condition
                ? GitHub.Runner.Sdk.StringUtil.Format(format, args)
                : string.Format(System.Globalization.CultureInfo.CurrentCulture, format, args));
        }

        private readonly bool m_condition;
    }

    private const string NegativeZeroJson ="{\"type\":2,\"map\":[{\"key\":{\"type\":0,\"lit\":\"A\"},\"value\":{\"type\":6,\"num\":-0.0}}]}";
    private const string NegativeZeroBareJson = "{\"type\":2,\"map\":[{\"key\":\"A\",\"value\":-0.0}]}";

    // Negative zero as a context value: the context is read by StringUtil
    // (the job message path) and by JsonUtility, and an env expression
    // reads it, so the text of a context number is known.
    private const string NegativeZeroContextJson = "{\"t\":2,\"d\":[{\"k\":\"github\",\"v\":{\"t\":2,\"d\":[{\"k\":\"nz\",\"v\":-0.0},{\"k\":\"nt\",\"v\":{\"t\":4,\"n\":-0.0}}]}}]}";

    private static void ContextCases()
    {
        var token = JsonUtility.FromString<TemplateToken>("{\"type\":2,\"map\":[{\"key\":\"A\",\"value\":{\"type\":3,\"expr\":\"github.nz\"}},{\"key\":\"B\",\"value\":{\"type\":3,\"expr\":\"github.nt\"}}]}");
        var readers = new (string, Func<DictionaryContextData>)[]
        {
            ("env-negative-zero-context-job", () => GitHub.Runner.Sdk.StringUtil.ConvertFromJson<PipelineContextData>(NegativeZeroContextJson) as DictionaryContextData),
            ("env-negative-zero-context-json", () => JsonUtility.FromString<PipelineContextData>(NegativeZeroContextJson) as DictionaryContextData),
        };
        foreach (var (name, read) in readers)
        {
            var output = new JObject { ["generated"] = name, ["method"] = "env" };
            var input = new JObject { ["method"] = "env" };
            Evaluate(read(), input, 10 * 1024 * 1024, output, token);
            Console.WriteLine(output.ToString(Formatting.None));
        }
    }

    private static TemplateToken NegativeZero()
    {
        var mapping = new MappingToken(null, null, null);
        mapping.Add(new StringToken(null, null, null, "A"), new NumberToken(null, null, null, -0.0));
        return mapping;
    }

    private static IEnumerable<(string, string, int, Func<int, TemplateToken>)> Searches()
    {
        yield return ("if-null-items", "if", 2_000_000, NullItems);
        yield return ("env-pairs", "env", 1_000_000, EnvPairs);
        yield return ("env-expression-pairs", "env", 1_000_000, EnvExpressionPairs);
        yield return ("env-duplicate-pairs", "env", 1_000_000, EnvDuplicatePairs);
        yield return ("if-expression-items", "if", 2_000_000, ExpressionItems);
    }

    // An if token: depth sequences nested in each other around a null.
    private static TemplateToken Nested(int depth)
    {
        TemplateToken token = new NullToken(null, null, null);
        for (var i = 0; i < depth; i++)
        {
            var sequence = new SequenceToken(null, null, null);
            sequence.Add(token);
            token = sequence;
        }
        return token;
    }

    private static TemplateToken NullItems(int count)
    {
        var sequence = new SequenceToken(null, null, null);
        for (var i = 0; i < count; i++)
        {
            sequence.Add(new NullToken(null, null, null));
        }
        return sequence;
    }

    private static TemplateToken EnvPairs(int count)
    {
        var mapping = new MappingToken(null, null, null);
        for (var i = 0; i < count; i++)
        {
            mapping.Add(new StringToken(null, null, null, "K" + i), new StringToken(null, null, null, "v"));
        }
        return mapping;
    }

    // Each value is a BasicExpressionToken that the unraveler expands.
    private static TemplateToken EnvExpressionPairs(int count)
    {
        var mapping = new MappingToken(null, null, null);
        for (var i = 0; i < count; i++)
        {
            mapping.Add(new StringToken(null, null, null, "K" + i), new BasicExpressionToken(null, null, null, "'v'"));
        }
        return mapping;
    }

    // Every key after the first repeats, so each later value is skipped.
    private static TemplateToken EnvDuplicatePairs(int count)
    {
        var mapping = new MappingToken(null, null, null);
        for (var i = 0; i < count; i++)
        {
            mapping.Add(new StringToken(null, null, null, "K"), new StringToken(null, null, null, "v"));
        }
        return mapping;
    }

    // Sequence items that are expressions take the sequence insertion path.
    private static TemplateToken ExpressionItems(int count)
    {
        var sequence = new SequenceToken(null, null, null);
        for (var i = 0; i < count; i++)
        {
            sequence.Add(new BasicExpressionToken(null, null, null, "null"));
        }
        return sequence;
    }
}

public sealed class NoTrace : GitHub.DistributedTask.ObjectTemplating.ITraceWriter
{
    public void Error(string format, params object[] args) { }
    public void Info(string format, params object[] args) { }
    public void Verbose(string format, params object[] args) { }
}

// Ported from Runner.Worker/Expressions/{Always,Cancelled,Failure,Success}Function.cs
// for a step outside a composite action. The runner reads the execution
// context from TemplateContext.State, which only EvaluateStepIf fills; the
// probe keeps the job status there under the same key, so a missing key
// fails the same way (the dictionary indexer throws).
public sealed class StepStatus : Function
{
    protected override object EvaluateCore(EvaluationContext context, out ResultMemory resultMemory)
    {
        resultMemory = null;
        if (Name.Equals("always", StringComparison.OrdinalIgnoreCase))
        {
            return true;
        }
        var templateContext = (TemplateContext)context.State;
        var status = templateContext.State["IExecutionContext"] as string;
        switch (Name.ToLowerInvariant())
        {
            case "success": return status == "Success";
            case "failure": return status == "Failure";
            default: return status == "Cancelled";
        }
    }
}

// hashFiles runs a node script in the runner; no case calls it.
public sealed class NoHashFiles : Function
{
    protected override object EvaluateCore(EvaluationContext context, out ResultMemory resultMemory)
    {
        throw new NotSupportedException("hashFiles is not part of the probe");
    }
}
