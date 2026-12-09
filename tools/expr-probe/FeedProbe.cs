using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using GitHub.DistributedTask.WebApi;
using GitHub.Services.WebApi;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Builds the live console feed message of the actions/runner results server
// for each case and prints one JSON line per case: the websocket fragments
// the runner sends, each as base64 of its bytes.
//
//   Test feed <cases.jsonl>
//
// A case line is {"name", "stepId", "startLine", "lines"}. A line is a string,
// {"text", "times"} for the text repeated that many times, or an array of
// these parts joined.
public static class FeedProbe
{
    // ResultServer.AppendLiveConsoleFeedAsync (Runner.Common/ResultsServer.cs:247-251).
    private const int FragmentBytes = 1 * 1024;

    // StringUtil.ConvertToJson (Runner.Sdk/Util/StringUtil.cs:12-18, 68-71);
    // the probe builds only the Sdk project, so the four lines are copied.
    private static readonly JsonSerializerSettings Settings = CreateSettings();

    private static JsonSerializerSettings CreateSettings()
    {
        var settings = new VssJsonMediaTypeFormatter().SerializerSettings;
        settings.DateParseHandling = DateParseHandling.None;
        settings.FloatParseHandling = FloatParseHandling.Double;
        return settings;
    }

    public static void Run(string casesFile)
    {
        foreach (var text in File.ReadAllLines(casesFile).Where(x => x.Length > 0))
        {
            var reader = new JsonTextReader(new StringReader(text)) { DateParseHandling = DateParseHandling.None };
            var input = JObject.Load(reader);
            var lines = input["lines"].Select(Expand).Select(Queue).Where(x => x != null).ToList();
            var wrapper = new TimelineRecordFeedLinesWrapper(new Guid((string)input["stepId"]), lines, (long)input["startLine"]);
            var bytes = Encoding.UTF8.GetBytes(JsonConvert.SerializeObject(wrapper, Formatting.Indented, Settings));
            var fragments = new JArray();
            for (var i = 0; i < bytes.Length; i += FragmentBytes)
            {
                fragments.Add(Convert.ToBase64String(bytes, i, Math.Min(FragmentBytes, bytes.Length - i)));
            }
            Console.WriteLine(new JObject { ["name"] = input["name"], ["fragments"] = fragments }.ToString(Formatting.None));
        }
    }

    private static string Expand(JToken line)
    {
        if (line.Type == JTokenType.String)
        {
            return (string)line;
        }
        if (line.Type == JTokenType.Array)
        {
            return string.Concat(line.Select(Expand));
        }
        return string.Concat(Enumerable.Repeat((string)line["text"], (int)line["times"]));
    }

    // JobServerQueue.QueueWebConsoleLine (Runner.Common/JobServerQueue.cs:236-252)
    // without the queue size limit: an empty line is dropped, a longer line
    // keeps its first 1024 UTF-16 code units and gets "...".
    private static string Queue(string line)
    {
        if (string.IsNullOrEmpty(line))
        {
            return null;
        }
        if (line.Length > 1024)
        {
            line = $"{line.Substring(0, 1024)}...";
        }
        return line;
    }
}
