using System;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Runs composite format cases through string.Format(CultureInfo.InvariantCulture, ...)
// and prints one JSON line per case with either "output" or "error".
//
//   Test format <cases.jsonl>
public static class FormatProbe
{
    public static void Run(string casesFile)
    {
        foreach (var line in File.ReadAllLines(casesFile, new UTF8Encoding(false)).Where(x => x.Length > 0))
        {
            var spec = JObject.Parse(line);
            var output = new JObject { ["name"] = spec["name"] };
            var format = (string)spec["format"];
            var args = spec["args"].Select(x => (object)(string)x).ToArray();
            try
            {
                output["output"] = string.Format(CultureInfo.InvariantCulture, format, args);
            }
            catch (Exception ex)
            {
                output["error"] = $"{ex.GetType().FullName}: {ex.Message}";
            }
            Console.WriteLine(output.ToString(Formatting.None));
        }
    }
}
