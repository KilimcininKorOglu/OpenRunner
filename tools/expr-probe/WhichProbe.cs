using System;
using System.IO;
using System.Linq;
using GitHub.Runner.Sdk;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// The `which` mode: for each case it builds a file tree in a new directory,
// sets PATH, the case's variables and the current directory, and calls
// WhichUtil.Which("docker", require: true) as DockerCommandManager does
// (src/Runner.Worker/Container/DockerCommandManager.cs:49). WhichUtil.cs
// is compiled in from src/Runner.Sdk/Util as it is.
internal static class WhichProbe
{
    private const string RootMark = "<root>";

    public static void Run(string casesPath)
    {
        var start = Directory.GetCurrentDirectory();
        foreach (var line in File.ReadAllLines(casesPath).Where(x => x.Length > 0))
        {
            var spec = JObject.Parse(line);
            CheckProcessEnv((JObject)spec["process_env"]);
            var root = Directory.CreateTempSubdirectory("which-").FullName;
            Build(root, (JArray)spec["entries"]);
            var env = (JObject)spec["env"] ?? new JObject();
            foreach (var variable in env.Properties())
            {
                Environment.SetEnvironmentVariable(variable.Name, Fill(variable.Value.ToString(), root));
            }
            var path = spec["path"];
            Environment.SetEnvironmentVariable("PATH", path.Type == JTokenType.Null ? null : Fill(path.ToString(), root));
            Directory.SetCurrentDirectory(Path.Combine(root, (string)spec["cwd"] ?? string.Empty));
            Console.WriteLine(Result((string)spec["case"], root).ToString(Formatting.None));
            Directory.SetCurrentDirectory(start);
            foreach (var variable in env.Properties())
            {
                Environment.SetEnvironmentVariable(variable.Name, null);
            }
        }
    }

    // A variable .NET cannot set (an empty value removes it) comes from the
    // environment run.sh starts the process with; stop when it is not there.
    private static void CheckProcessEnv(JObject expected)
    {
        foreach (var variable in expected?.Properties() ?? Enumerable.Empty<JProperty>())
        {
            var actual = Environment.GetEnvironmentVariable(variable.Name);
            if (actual != variable.Value.ToString())
            {
                throw new InvalidOperationException($"process variable {variable.Name} is '{actual}', the case needs '{variable.Value}'");
            }
        }
    }

    private static JObject Result(string name, string root)
    {
        var result = new JObject { ["case"] = name };
        try
        {
            result["found"] = WhichUtil.Which("docker", require: true).Replace(root, RootMark);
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

    // Entries: {"dir": path, "mode"?}, {"file": path, "mode"?} or
    // {"link": path, "target"}. Parents are made as needed; modes are set
    // after every entry exists, deepest first, so a closed directory can
    // still hold entries.
    private static void Build(string root, JArray entries)
    {
        foreach (var entry in entries.Cast<JObject>())
        {
            Make(root, entry);
        }
        foreach (var entry in entries.Cast<JObject>().Reverse().Where(x => x["mode"] != null))
        {
            var target = Path.Combine(root, (string)(entry["dir"] ?? entry["file"]));
            File.SetUnixFileMode(target, (UnixFileMode)Convert.ToInt32((string)entry["mode"], 8));
        }
    }

    private static void Make(string root, JObject entry)
    {
        var relative = (string)(entry["dir"] ?? entry["file"] ?? entry["link"]);
        var full = Path.Combine(root, relative);
        Directory.CreateDirectory(Path.GetDirectoryName(full));
        if (entry["dir"] != null)
        {
            Directory.CreateDirectory(full);
        }
        else if (entry["file"] != null)
        {
            File.WriteAllText(full, string.Empty);
            File.SetUnixFileMode(full, (UnixFileMode)Convert.ToInt32("755", 8));
        }
        else
        {
            File.CreateSymbolicLink(full, Fill((string)entry["target"], root));
        }
    }

    private static string Fill(string text, string root) => text.Replace(RootMark, root);
}
