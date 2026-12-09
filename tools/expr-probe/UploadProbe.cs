using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using GitHub.Services.Results.Client;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

// Runs the step log upload of the actions/runner ResultsHttpClient without the
// Azure SDK (useSdk false) and prints one JSON line per case: the requests the
// client gives its HTTP handler, and the exception it ends with.
//
//   Test upload
//
// A case is a blob storage type and the two flags of UploadLogFile
// (ResultsHttpClient.cs:424-451): firstBlock and finalize. A local handler
// answers every request; nothing leaves the process.
public static class UploadProbe
{
    // A signed query with escaped bytes, to show how the client passes it on.
    private const string SignedUrl = "https://blob.example.com/container/blob?sv=2025-11-05&sig=a%2Bb%2Fc%3D";

    // A block file as the runner writes it: a BOM and one line.
    private const string Block = "﻿2000-02-29T12:34:56.7890000Z line\n";

    public static void Run()
    {
        var file = Path.Combine(Path.GetTempPath(), "upload-probe-block");
        File.WriteAllText(file, Block, new UTF8Encoding(false));
        foreach (var storage in new[] { "BLOB_STORAGE_TYPE_AZURE", "BLOB_STORAGE_TYPE_UNSPECIFIED" })
        {
            foreach (var (first, finalize) in new[] { (true, true), (true, false), (false, false), (false, true) })
            {
                Console.WriteLine(Case(storage, first, finalize, file).GetAwaiter().GetResult());
            }
        }
    }

    private static async Task<string> Case(string storage, bool first, bool finalize, string file)
    {
        var handler = new RecordingHandler(storage);
        var client = new ResultsHttpClient(new Uri("https://results.example.com/"), handler, "synthetic-token", true, false);
        string error = null;
        try
        {
            await client.UploadResultsStepLogAsync(
                "00000000-0000-0000-0000-000000000001",
                "00000000-0000-0000-0000-000000000002",
                new Guid("00000000-0000-0000-0000-000000000003"),
                file, finalize, first, 1, CancellationToken.None);
        }
        catch (Exception e)
        {
            error = e.GetType().Name + ": " + e.Message;
        }
        return JsonConvert.SerializeObject(new JObject
        {
            ["storage"] = storage,
            ["first_block"] = first,
            ["finalize"] = finalize,
            ["requests"] = new JArray(handler.Requests),
            ["error"] = error,
        }, Formatting.None, new JsonSerializerSettings { StringEscapeHandling = StringEscapeHandling.EscapeNonAscii });
    }

    private sealed class RecordingHandler : HttpMessageHandler
    {
        private readonly string _storage;

        public RecordingHandler(string storage)
        {
            _storage = storage;
        }

        public List<JObject> Requests { get; } = new List<JObject>();

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            var record = new JObject
            {
                ["method"] = request.Method.Method,
                ["url"] = request.RequestUri.AbsoluteUri,
                ["headers"] = Headers(request.Headers),
            };
            if (request.Content != null)
            {
                record["content_headers"] = Headers(request.Content.Headers);
                record["body"] = Body(Encoding.UTF8.GetString(await request.Content.ReadAsByteArrayAsync(cancellationToken)));
            }
            Requests.Add(record);
            var response = Answer(request);
            // The client's request trace reads it, as a real transport sets it.
            response.RequestMessage = request;
            return response;
        }

        private HttpResponseMessage Answer(HttpRequestMessage request)
        {
            if (request.Method == HttpMethod.Put)
            {
                return new HttpResponseMessage(HttpStatusCode.Created);
            }
            var json = request.RequestUri.AbsolutePath.EndsWith("Metadata", StringComparison.Ordinal)
                ? new JObject { ["ok"] = true }
                : new JObject { ["logs_url"] = SignedUrl, ["blob_storage_type"] = _storage };
            return new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent(json.ToString(Formatting.None), Encoding.UTF8, "application/json"),
            };
        }

        // The metadata call sends the current time; it is replaced so that the
        // results do not change from run to run.
        private static string Body(string text)
        {
            if (!text.StartsWith("{", StringComparison.Ordinal))
            {
                return text;
            }
            var json = JObject.Parse(text);
            if (json.ContainsKey("uploaded_at"))
            {
                json["uploaded_at"] = "<time>";
            }
            return json.ToString(Formatting.None);
        }

        // Each header as name and its values in order; a value the client
        // never set is absent.
        private static JArray Headers(System.Net.Http.Headers.HttpHeaders headers)
        {
            return new JArray(headers.Select(h => new JArray(h.Key, string.Join(", ", h.Value))));
        }
    }
}
