using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using GitHub.Runner.Sdk;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Records what WhichUtil.Which(command, require: true) finds on Windows. For
// each case it builds a file tree in a new directory, sets Path, PATHEXT, the
// case's variables and the current directory. `<root>` stands for the
// directory of the case.
internal static class Program
{
    private const string RootMark = "<root>";

    private static void Main(string[] args)
    {
        var lines = File.ReadAllLines(args[0]).Where(x => x.Length > 0)
            .Select(x => Run(JObject.Parse(x)).ToString(Formatting.None));
        File.WriteAllText(args[1], string.Concat(lines.Select(x => x + "\n")));
    }

    private static JObject Run(JObject spec)
    {
        var start = Directory.GetCurrentDirectory();
        var root = Directory.CreateTempSubdirectory("which-").FullName;
        var entries = spec["entries"].Cast<JObject>().ToList();
        entries.ForEach(x => Make(root, x));
        var env = ((JObject)spec["env"] ?? new JObject()).Properties()
            .ToDictionary(x => x.Name, x => Fill(x.Value.ToString(), root));
        env["Path"] = Text(spec["path"], root);
        env["PATHEXT"] = Text(spec["pathext"], root);
        Set(env, x => x.Value);
        Directory.SetCurrentDirectory(Path.Combine(root, (string)spec["cwd"] ?? string.Empty));
        try
        {
            return Result(spec, root);
        }
        finally
        {
            Directory.SetCurrentDirectory(start);
            Set(env, _ => null);
            Directory.Delete(root, recursive: true);
        }
    }

    private static string Text(JToken value, string root) =>
        value == null || value.Type == JTokenType.Null ? null : Fill((string)value, root);

    private static void Set(Dictionary<string, string> env, Func<KeyValuePair<string, string>, string> value)
    {
        foreach (var variable in env)
        {
            Environment.SetEnvironmentVariable(variable.Key, value(variable));
        }
    }

    private static JObject Result(JObject spec, string root)
    {
        var result = new JObject { ["case"] = spec["case"] };
        try
        {
            result["found"] = WhichUtil.Which(Fill((string)spec["command"], root), require: true).Replace(root, RootMark);
        }
        catch (Exception ex)
        {
            result["error"] = new JObject
            {
                ["type"] = ex.GetType().FullName,
                ["message"] = ex.Message.Replace(root, RootMark),
            };
        }
        return result;
    }

    // Entries: {"dir": path}, {"file": path} or {"link": path, "target"}.
    // Parents are made as needed.
    private static void Make(string root, JObject entry)
    {
        var full = Path.Combine(root, (string)(entry["dir"] ?? entry["file"] ?? entry["link"]));
        Directory.CreateDirectory(Path.GetDirectoryName(full));
        if (entry["dir"] != null)
        {
            Directory.CreateDirectory(full);
        }
        else if (entry["file"] != null)
        {
            File.WriteAllText(full, string.Empty);
        }
        else
        {
            var target = Fill((string)entry["target"], root);
            if (Directory.Exists(Path.Combine(Path.GetDirectoryName(full), target)))
            {
                Directory.CreateSymbolicLink(full, target);
            }
            else
            {
                File.CreateSymbolicLink(full, target);
            }
        }
    }

    private static string Fill(string text, string root) => text.Replace(RootMark, root);
}
