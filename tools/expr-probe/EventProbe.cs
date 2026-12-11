using System;
using System.IO;
using System.Linq;
using System.Text;
using GitHub.DistributedTask.Pipelines.ContextData;
using GitHub.Services.WebApi;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Writes the event payload file of each case the way the runner does before
// each step, then prints one JSON line per case with the bytes of the file.
//
//   Test event <cases.tsv>
//
// A case line is "<name>\t<github>"; <github> is the text of the github
// context in job message form, read with the runner's JsonUtility. A result
// line holds the file bytes as hex, null when no file is written, or the
// stage that failed ("read" or "write") with the exception type and message.
public static class EventProbe
{
    private static readonly JsonSerializerSettings Settings = new()
    {
        StringEscapeHandling = StringEscapeHandling.EscapeNonAscii,
    };

    public static void Run(string casesFile)
    {
        foreach (var line in File.ReadAllLines(casesFile, new UTF8Encoding(false)).Where(x => x.Length > 0))
        {
            var tab = line.IndexOf('\t');
            var output = new JObject { ["name"] = line.Substring(0, tab) };
            var stage = "read";
            try
            {
                var github = JsonUtility.FromString<PipelineContextData>(line.Substring(tab + 1));
                stage = "write";
                output["file"] = Write(github as DictionaryContextData);
            }
            catch (Exception ex)
            {
                output["stage"] = stage;
                output["error"] = $"{ex.GetType().FullName}: {ex.Message}";
            }
            Console.WriteLine(JsonConvert.SerializeObject(output, Formatting.None, Settings));
        }
    }

    // WriteWebhookPayload (Runner.Worker/ExecutionContext.cs:1320-1336) with
    // GetGitHubContext("event") (ExecutionContext.cs:679-698): the file is
    // written only when the github context holds the key.
    private static string Write(DictionaryContextData github)
    {
        if (!github.TryGetValue("event", out var value))
        {
            return null;
        }
        string text = value is StringContextData
            ? value as StringContextData
            : value.ToJToken().ToString(Formatting.Indented);
        var path = Path.GetTempFileName();
        File.WriteAllText(path, text, new UTF8Encoding(false));
        var bytes = File.ReadAllBytes(path);
        File.Delete(path);
        return Convert.ToHexString(bytes).ToLowerInvariant();
    }
}
