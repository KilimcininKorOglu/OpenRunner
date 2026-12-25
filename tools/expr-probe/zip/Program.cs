using System;
using System.Collections.Generic;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Nodes;

// For each case it writes an archive, unpacks it with
// ZipFile.ExtractToDirectory(archive, staging) as ActionManager does on
// Windows (src/Runner.Worker/ActionManager.cs:1320), and records the bytes of
// the archive, the exception and every file and directory below the case's
// directory. The staging directory is <root>/a/b, so an entry that leaves it
// is in the list too.
internal static class Program
{
    private static readonly JsonSerializerOptions Plain = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };

    public static void Main(string[] args)
    {
        var results = File.ReadAllLines(args[0]).Where(x => x.Length > 0).Select(x => Run(JsonNode.Parse(x)));
        File.WriteAllText(args[1], string.Concat(results.Select(x => x.ToJsonString(Plain) + "\n")));
    }

    private static JsonObject Run(JsonNode spec)
    {
        var root = Directory.CreateTempSubdirectory("zip-").FullName;
        var archive = Path.Combine(root, "archive.zip");
        var staging = Path.Combine(root, "a", "b");
        Directory.CreateDirectory(staging);
        var bytes = Bytes(spec);
        File.WriteAllBytes(archive, bytes);
        var result = new JsonObject { ["case"] = (string)spec["case"], ["zip"] = Convert.ToHexString(bytes).ToLowerInvariant() };
        try
        {
            ZipFile.ExtractToDirectory(archive, staging);
        }
        catch (Exception ex)
        {
            result["error"] = ex.GetType().FullName;
            result["message"] = ex.Message.Replace(root, "<root>");
        }
        File.Delete(archive);
        result["tree"] = Tree(root);
        return result;
    }

    // "raw" is the whole archive as hex. Else the archive holds "entries", and
    // each edit of "edits" writes "hex" at "offset" behind every place that
    // holds the bytes "at". "cut" removes bytes from the end.
    private static byte[] Bytes(JsonNode spec)
    {
        if (spec["raw"] != null)
        {
            return Convert.FromHexString((string)spec["raw"]);
        }
        var stream = new MemoryStream();
        using (var zip = new ZipArchive(stream, ZipArchiveMode.Create, leaveOpen: true))
        {
            foreach (var item in spec["entries"].AsArray())
            {
                Add(zip, item);
            }
        }
        var bytes = stream.ToArray();
        foreach (var edit in spec["edits"]?.AsArray() ?? new JsonArray())
        {
            Edit(bytes, Convert.FromHexString((string)edit["at"]), (int)edit["offset"], Convert.FromHexString((string)edit["hex"]));
        }
        return bytes[..^((int?)spec["cut"] ?? 0)];
    }

    private static void Add(ZipArchive zip, JsonNode item)
    {
        var level = (bool?)item["stored"] == true ? CompressionLevel.NoCompression : CompressionLevel.Optimal;
        var entry = zip.CreateEntry((string)item["name"], level);
        entry.LastWriteTime = new DateTimeOffset(2026, 1, 2, 3, 4, 6, TimeSpan.Zero);
        if (item["mode"] != null)
        {
            entry.ExternalAttributes = Convert.ToInt32((string)item["mode"], 8) << 16;
        }
        var data = (string)item["data"] ?? string.Empty;
        if (data.Length > 0)
        {
            using var content = entry.Open();
            content.Write(Encoding.UTF8.GetBytes(data));
        }
    }

    private static void Edit(byte[] bytes, byte[] at, int offset, byte[] value)
    {
        for (var i = 0; i + at.Length <= bytes.Length; i++)
        {
            if (bytes.AsSpan(i, at.Length).SequenceEqual(at))
            {
                value.CopyTo(bytes, i + offset);
            }
        }
    }

    // The extended prefix keeps names that end with a dot or a space.
    private static JsonArray Tree(string root)
    {
        var start = OperatingSystem.IsWindows() ? @"\\?\" + root : root;
        var found = new List<(string, JsonObject)>();
        foreach (var path in Directory.EnumerateFileSystemEntries(start, "*", SearchOption.AllDirectories))
        {
            var name = path[(start.Length + 1)..].Replace(Path.DirectorySeparatorChar, '/');
            var item = new JsonObject { ["path"] = name };
            if (File.GetAttributes(path).HasFlag(FileAttributes.ReparsePoint))
            {
                item["link"] = new FileInfo(path).LinkTarget;
            }
            else if (File.Exists(path))
            {
                item["data"] = Encoding.UTF8.GetString(File.ReadAllBytes(path));
            }
            found.Add((name, item));
        }
        found.Sort((x, y) => string.CompareOrdinal(x.Item1, y.Item1));
        return new JsonArray(found.Select(x => (JsonNode)x.Item2).ToArray());
    }
}
