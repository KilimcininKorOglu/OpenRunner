using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using GitHub.DistributedTask.Logging;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Runs masking cases through the actions/runner SecretMasker with the value
// encoders the runner adds, and prints one JSON line per case.
//
//   Test encode <values.jsonl>   a line is a JSON string
//   Test mask <cases.jsonl>      a line is a JSON object:
//     "variables": secret variable values, added as Worker.cs:160-171 does
//     "regexes":   regex mask hints, added as Worker.cs:180-184 does
//     "values":    other secrets (endpoint parameters, the token base64)
//     "commands":  add-mask data, added as ActionCommandManager.cs does
//     "inputs":    text to mask
//     "encode":    strings; each encoding of each, between "<" and ">", is
//                  masked too
public static class MaskProbe
{
    // HostContext.cs:103-113, in the order the runner adds them.
    private static readonly (string Name, ValueEncoder Encoder)[] s_encoders =
    {
        ("Base64StringEscape", ValueEncoders.Base64StringEscape),
        ("Base64StringEscapeShift1", ValueEncoders.Base64StringEscapeShift1),
        ("Base64StringEscapeShift2", ValueEncoders.Base64StringEscapeShift2),
        ("CommandLineArgumentEscape", ValueEncoders.CommandLineArgumentEscape),
        ("ExpressionStringEscape", ValueEncoders.ExpressionStringEscape),
        ("JsonStringEscape", ValueEncoders.JsonStringEscape),
        ("UriDataEscape", ValueEncoders.UriDataEscape),
        ("XmlDataEscape", ValueEncoders.XmlDataEscape),
        ("TrimDoubleQuotes", ValueEncoders.TrimDoubleQuotes),
        ("PowerShellPreAmpersandEscape", ValueEncoders.PowerShellPreAmpersandEscape),
        ("PowerShellPostAmpersandEscape", ValueEncoders.PowerShellPostAmpersandEscape),
    };

    public static void Encode(string path)
    {
        foreach (var line in File.ReadAllLines(path).Where(x => x.Length > 0))
        {
            var value = JsonConvert.DeserializeObject<string>(line);
            var output = new JObject { ["value"] = value };
            foreach (var (name, encoder) in s_encoders)
            {
                output[name] = encoder(value);
            }
            Console.WriteLine(Json(output));
        }
    }

    // Escapes every non-ASCII character, so a lone surrogate that the .NET
    // engine produces stays visible instead of becoming U+FFFD.
    private static string Json(JObject output)
    {
        return JsonConvert.SerializeObject(output, new JsonSerializerSettings
        {
            StringEscapeHandling = StringEscapeHandling.EscapeNonAscii,
        });
    }

    // Prints the UTF-16 code units that the .NET engine's \b counts as word
    // characters, as inclusive hex ranges, one per line.
    public static void WordCharacters()
    {
        PrintUnits(new System.Text.RegularExpressions.Regex(@"^\b"));
    }

    // Prints the UTF-16 code units one class matches on its own (\d or \s),
    // in the same form as WordCharacters.
    public static void ClassCharacters(string escape)
    {
        PrintUnits(new System.Text.RegularExpressions.Regex(@"\A" + escape + @"\z"));
    }

    private static void PrintUnits(System.Text.RegularExpressions.Regex regex)
    {
        int? start = null;
        for (var unit = 0; unit <= 0x10000; unit++)
        {
            var member = unit <= 0xFFFF && regex.IsMatch(((char)unit).ToString());
            if (member && start == null)
            {
                start = unit;
            }
            else if (!member && start != null)
            {
                Console.WriteLine($"{start:X4}..{unit - 1:X4}");
                start = null;
            }
        }
    }

    // The PowerShell encoders call the culture-sensitive String.IndexOf("&+").
    // Prints, as inclusive hex ranges of code points, each code point c that
    // changes the result from an ordinal search: "between" when "x&c+y"
    // matches, "after" when "x&+cy" does not, "before" when "xc&+y" matches
    // somewhere other than at the ampersand.
    public static void AmpersandSearch()
    {
        Console.WriteLine($"culture '{System.Globalization.CultureInfo.CurrentCulture.Name}'");
        PrintRanges("between", c => ("x&" + c + "+y").IndexOf("&+") != -1);
        PrintRanges("after", c => ("x&+" + c + "y").IndexOf("&+") == -1);
        PrintRanges("before", c => ("x" + c + "&+y").IndexOf("&+") != 1 + c.Length);
    }

    // Prints a search corpus: one line per string with its UTF-16 code units
    // in hex, then IndexOf("&+") and LastIndexOf("&") as the PowerShell
    // encoders call them. The samples are the first and last code point of
    // each range in ampersand-search.txt, put around "&" and "+".
    //   full:   every code point alone, every pair of samples, and `count`
    //           seeded random triples (the equivalence check of the ICU port)
    //   sample: every sample alone, and `count` seeded random pairs and
    //           triples (the fixture the Rust tests read)
    public static void SearchCorpus(string rangesPath, string mode, int count)
    {
        var points = new List<string> { "a", "&", "+", " " };
        foreach (var line in File.ReadAllLines(rangesPath).Where(x => x.Contains("..")))
        {
            var range = line.Split(' ')[1].Split("..");
            points.Add(char.ConvertFromUtf32(Convert.ToInt32(range[0], 16)));
            points.Add(char.ConvertFromUtf32(Convert.ToInt32(range[1], 16)));
        }
        var samples = points.Distinct().ToArray();
        var output = new StreamWriter(Console.OpenStandardOutput());
        void Emit(string s) => output.WriteLine($"{string.Join(" ", s.Select(c => ((int)c).ToString("X4")))}\t{s.IndexOf("&+")}\t{s.LastIndexOf("&")}");
        void Alone(string c)
        {
            Emit("x&" + c + "+y");
            Emit("x&+" + c + "y");
            Emit("x" + c + "&+y");
            Emit("x&" + c + "y");
            Emit("x" + c + "&y");
        }
        void Pair(string first, string second)
        {
            Emit("x&" + first + second + "+y");
            Emit("x&+" + first + second + "y");
            Emit("x" + first + second + "&+y");
            Emit("x" + first + "&" + second + "y");
        }
        var random = new Random(20261208);
        string Pick() => samples[random.Next(samples.Length)];
        if (mode == "full")
        {
            for (var point = 0; point <= 0x10FFFF; point++)
            {
                if (point < 0xD800 || point > 0xDFFF)
                {
                    Alone(char.ConvertFromUtf32(point));
                }
            }
            foreach (var first in samples)
            {
                foreach (var second in samples)
                {
                    Pair(first, second);
                }
            }
        }
        else
        {
            foreach (var c in samples)
            {
                Alone(c);
            }
            for (var i = 0; i < count; i++)
            {
                Pair(Pick(), Pick());
            }
        }
        for (var i = 0; i < count; i++)
        {
            var a = Pick();
            var b = Pick();
            var c = Pick();
            Emit("x" + a + "&" + b + "+" + c + "y");
            Emit("x&" + a + b + c + "+y");
        }
        output.Flush();
    }

    private static void PrintRanges(string name, Func<string, bool> test)
    {
        int? start = null;
        for (var point = 0; point <= 0x110000; point++)
        {
            var surrogate = point >= 0xD800 && point <= 0xDFFF;
            var hit = point <= 0x10FFFF && !surrogate && test(char.ConvertFromUtf32(point));
            if (hit && start == null)
            {
                start = point;
            }
            else if (!hit && start != null && !surrogate)
            {
                Console.WriteLine($"{name} {start:X4}..{point - 1:X4}");
                start = null;
            }
        }
    }

    public static void Mask(string path)
    {
        foreach (var line in File.ReadAllLines(path).Where(x => x.Length > 0))
        {
            var input = JObject.Parse(line);
            var output = new JObject { ["case"] = input };
            try
            {
                var masker = CreateMasker(input);
                var texts = Inputs(input);
                output["inputs"] = new JArray(texts);
                output["masked"] = new JArray(texts.Select(masker.MaskSecrets));
            }
            catch (Exception ex)
            {
                output["error"] = ex.GetType().Name;
            }
            Console.WriteLine(Json(output));
        }
    }

    private static string[] Strings(JObject input, string name)
    {
        return input[name]?.ToObject<string[]>() ?? Array.Empty<string>();
    }

    private static string[] Inputs(JObject input)
    {
        var encoded = Strings(input, "encode")
            .SelectMany(value => s_encoders.Select(e => "<" + e.Encoder(value) + ">"));
        return Strings(input, "inputs").Concat(encoded).ToArray();
    }

    private static SecretMasker CreateMasker(JObject input)
    {
        var masker = new SecretMasker();
        foreach (var (_, encoder) in s_encoders)
        {
            masker.AddValueEncoder(encoder);
        }
        foreach (var variable in Strings(input, "variables"))
        {
            // Worker.cs:160-171.
            var value = variable?.Trim() ?? string.Empty;
            masker.AddValue(value);
            var split = value.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            foreach (var item in split)
            {
                masker.AddValue(item);
            }
        }
        foreach (var pattern in Strings(input, "regexes"))
        {
            // Worker.cs:180-184.
            masker.AddRegex(pattern);
            masker.AddValue(pattern);
        }
        foreach (var value in Strings(input, "values"))
        {
            masker.AddValue(value);
        }
        foreach (var data in Strings(input, "commands"))
        {
            // ActionCommandManager.cs:429-448 (add-mask).
            if (string.IsNullOrWhiteSpace(data))
            {
                continue;
            }
            masker.AddValue(data);
            var split = data.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            foreach (var item in split)
            {
                masker.AddValue(item);
            }
        }
        return masker;
    }
}
