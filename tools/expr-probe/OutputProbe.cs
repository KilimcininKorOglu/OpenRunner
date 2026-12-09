using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Runs each case through a real child process and reads its output the way
// the runner's ProcessInvoker does, then prints one JSON line per case and
// stream: the lines the runner gets.
//
//   Test output <cases.jsonl>
//
// A case line is {"name", "writes"}. Each write is a list of parts that are
// joined: a hex string, or {"hex", "times"} for the bytes repeated. The child
// writes each write in one call and pauses between writes, so a write ends
// where a read ends.
public static class OutputProbe
{
    private static readonly JsonSerializerSettings Settings = new()
    {
        StringEscapeHandling = StringEscapeHandling.EscapeNonAscii,
    };

    public static void Run(string casesFile)
    {
        foreach (var text in File.ReadAllLines(casesFile).Where(x => x.Length > 0))
        {
            var input = JObject.Parse(text);
            var files = input["writes"].Select(Write).ToList();
            foreach (var stream in new[] { "stdout", "stderr" })
            {
                var output = new JObject
                {
                    ["name"] = (string)input["name"],
                    ["stream"] = stream,
                    ["lines"] = new JArray(Read(files, stream)),
                };
                Console.WriteLine(JsonConvert.SerializeObject(output, Formatting.None, Settings));
            }
            files.ForEach(File.Delete);
        }
    }

    private static string Write(JToken parts)
    {
        var bytes = parts.SelectMany(Part).ToArray();
        var path = Path.GetTempFileName();
        File.WriteAllBytes(path, bytes);
        return path;
    }

    private static IEnumerable<byte> Part(JToken part)
    {
        if (part.Type == JTokenType.String)
        {
            return Convert.FromHexString((string)part);
        }
        var once = Convert.FromHexString((string)part["hex"]);
        return Enumerable.Repeat(once, (int)part["times"]).SelectMany(x => x);
    }

    // The process settings of ProcessInvoker.ExecuteAsync with outputEncoding
    // null (Runner.Sdk/ProcessInvoker.cs:224-260): no StandardOutputEncoding,
    // so .NET picks its default.
    private static List<string> Read(List<string> files, string stream)
    {
        var redirect = stream == "stderr" ? " >&2" : "";
        var info = new ProcessStartInfo("/bin/sh")
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        info.ArgumentList.Add("-c");
        info.ArgumentList.Add($"for f; do cat \"$f\"{redirect}; sleep 0.2; done");
        info.ArgumentList.Add("sh");
        files.ForEach(info.ArgumentList.Add);
        using var process = Process.Start(info);
        var reader = stream == "stderr" ? process.StandardError : process.StandardOutput;
        var other = stream == "stderr" ? process.StandardOutput : process.StandardError;
        var drain = other.ReadToEndAsync();
        var buffer = new ConcurrentQueue<string>();
        StartReadStream(reader, buffer).Wait();
        drain.Wait();
        process.WaitForExit();
        return buffer.ToList();
    }

    // The loop of ProcessInvoker.StartReadStream (Runner.Sdk/ProcessInvoker.cs:507-519).
    private static Task StartReadStream(StreamReader reader, ConcurrentQueue<string> dataBuffer)
    {
        return Task.Run(() =>
        {
            while (!reader.EndOfStream)
            {
                string line = reader.ReadLine();
                if (line != null)
                {
                    dataBuffer.Enqueue(line);
                }
            }
        });
    }
}
