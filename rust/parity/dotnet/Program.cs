// Runs the C# implementation over rust/parity/cases.json and writes what it produced.
// usage: dotnet run -- <cases.json> <out.json> <work dir> <library dir> <fixtures dir>
using System.Reflection;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using Kea.Core;
using Kea.Web;
using Kea.Web.Library;
using Microsoft.Extensions.Options;

string casesPath = args[0], outPath = args[1], work = args[2], libDir = args[3], fixtures = args[4];
JsonNode cases = JsonNode.Parse(File.ReadAllText(casesPath))!;
JsonObject output = new();

JsonSerializerOptions web = new(JsonSerializerDefaults.Web)
{
    Converters = { new JsonStringEnumConverter(JsonNamingPolicy.CamelCase) },
    DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
};

IEnumerable<string?> Strings(string key) => cases[key]!.AsArray().Select(n => n?.GetValue<string>());

// --- links ---
JsonArray urls = new();
foreach (string? input in Strings("urls"))
{
    bool ok = WebtoonUrl.TryParse(input, out WebtoonUrl? url, out string? error);
    urls.Add(ok
        ? new JsonObject { ["ok"] = true, ["lang"] = url!.Language, ["genre"] = url.Genre, ["slug"] = url.Slug, ["titleNo"] = url.TitleNo, ["listUrl"] = url.ToString(), ["page2"] = url.PageUrl(2).ToString() }
        : new JsonObject { ["ok"] = false, ["error"] = error });
}
output["urls"] = urls;

// --- naming ---
output["sanitize"] = new JsonArray(cases["sanitize"]!.AsArray()
    .Select(c => (JsonNode?)FileNaming.Sanitize(c![0]?.GetValue<string>(), c[1]!.GetValue<string>())).ToArray());
output["chapterLabel"] = new JsonArray(cases["chapterLabel"]!.AsArray()
    .Select(c => (JsonNode?)FileNaming.ChapterLabel(c![0]!.GetValue<int>(), c[1]?.GetValue<string>())).ToArray());
output["imageFileName"] = new JsonArray(cases["imageFileName"]!.AsArray()
    .Select(c => (JsonNode?)FileNaming.ImageFileName(c![0]!.GetValue<string>(), c[1]!.GetValue<int>(), c[2]!.GetValue<int>(), c[3]!.GetValue<string>())).ToArray());

string uniqueDir = Path.Combine(work, "unique");
output["ensureUnique"] = new JsonArray(Strings("ensureUnique")
    .Select(n => (JsonNode?)Path.GetFileName(FileNaming.EnsureUnique(Path.Combine(uniqueDir, n!)))).ToArray());

output["formats"] = new JsonArray(Strings("formats")
    .Select(f => (JsonNode?)(SaveFormats.TryParse(f, out SaveFormat sf) ? sf.CliName() : null)).ToArray());

// --- natural sorting ---
var listingComparer = (IComparer<string>)typeof(LibraryService).GetNestedType("NaturalComparer", BindingFlags.NonPublic)!
    .GetField("Instance", BindingFlags.Public | BindingFlags.Static)!.GetValue(null)!;
JsonArray sortFiles = new(), sortListing = new();
foreach (JsonNode? list in cases["sort"]!.AsArray())
{
    List<string> names = list!.AsArray().Select(n => n!.GetValue<string>()).ToList();
    sortFiles.Add(new JsonArray(names.OrderBy(n => n, LibraryService.NaturalFileComparer.Instance).Select(n => (JsonNode?)n).ToArray()));
    sortListing.Add(new JsonArray(names.OrderBy(n => n, listingComparer).Select(n => (JsonNode?)n).ToArray()));
}
output["sortFiles"] = sortFiles;
output["sortListing"] = sortListing;

// --- scraping ---
JsonObject lists = new(), images = new();
foreach (string? f in Strings("listHtml"))
{
    string html = File.ReadAllText(Path.Combine(fixtures, f!));
    lists[f!] = new JsonArray(WebtoonScraper.ParseChapterList(html)
        .Select(c => (JsonNode?)new JsonObject { ["episodeNo"] = c.EpisodeNo, ["url"] = c.Url, ["name"] = c.Name }).ToArray());
}
foreach (string? f in Strings("imageHtml"))
{
    string html = File.ReadAllText(Path.Combine(fixtures, f!));
    images[f!] = new JsonArray(WebtoonScraper.ParseChapterImages(html).Select(u => (JsonNode?)u.AbsoluteUri).ToArray());
}
output["listHtml"] = lists;
output["imageHtml"] = images;

// --- JSON writing ---
output["jsonStrings"] = new JsonArray(Strings("jsonStrings").Select(s => (JsonNode?)JsonSerializer.Serialize(s, web)).ToArray());
output["jsonDoubles"] = new JsonArray(cases["jsonDoubles"]!.AsArray().Select(d => (JsonNode?)JsonSerializer.Serialize(d!.GetValue<double>(), web)).ToArray());
output["jsonDates"] = new JsonArray(Strings("jsonDates").Select(d => (JsonNode?)JsonSerializer.Serialize(DateTimeOffset.Parse(d!), web)).ToArray());

// --- paths ---
output["fullPath"] = new JsonArray(Strings("fullPath").Select(p => (JsonNode?)Path.GetFullPath(p!)).ToArray());
output["relativePath"] = new JsonArray(cases["relativePath"]!.AsArray().Select(c => (JsonNode?)Path.GetRelativePath(c![0]!.GetValue<string>(), c[1]!.GetValue<string>())).ToArray());
output["directoryName"] = new JsonArray(Strings("directoryName").Select(p => (JsonNode?)Path.GetDirectoryName(p)).ToArray());
output["extension"] = new JsonArray(Strings("directoryName").Select(p => (JsonNode?)Path.GetExtension(p)).ToArray());
output["stem"] = new JsonArray(Strings("directoryName").Select(p => (JsonNode?)Path.GetFileNameWithoutExtension(p)).ToArray());

// --- the library ---
LibraryService library = new(Options.Create(new KeaOptions { LibraryPath = libDir }));
string root = Path.GetFullPath(libDir);
string? Rel(string? full) => full is null ? null : full == root ? "<root>" : full.StartsWith(root + "/") ? "<root>/" + full[(root.Length + 1)..] : "OUTSIDE:" + full;
output["resolve"] = new JsonArray(Strings("resolve").Select(p => (JsonNode?)(library.TryResolve(p, out string? f) ? Rel(f) : null)).ToArray());
output["resolveFile"] = new JsonArray(Strings("resolve").Select(p => (JsonNode?)(library.TryResolveFile(p, out string? f) ? Rel(f) : null)).ToArray());
output["listing"] = new JsonArray(Strings("listing").Select(p => (JsonNode?)(library.List(p) is { } l ? JsonSerializer.Serialize(l, web) : null)).ToArray());
output["scheduled"] = new JsonArray(library.GetScheduledComics().OrderBy(c => c.RelativePath, StringComparer.Ordinal)
    .Select(c => (JsonNode?)(c.RelativePath + " " + c.Meta.RecheckIntervalDays)).ToArray());

// --- meta files ---
output["meta"] = new JsonArray(Strings("meta").Select(text =>
{
    try
    {
        KeaMeta? m = JsonSerializer.Deserialize<KeaMeta>(text!, new JsonSerializerOptions { PropertyNameCaseInsensitive = true });
        return (JsonNode?)(m is null ? null : JsonSerializer.Serialize(m, new JsonSerializerOptions { WriteIndented = true }));
    }
    catch { return null; }
}).ToArray());

// --- images ---
MethodInfo ext = typeof(KeaDownloader).GetMethod("ImageExtension", BindingFlags.NonPublic | BindingFlags.Static)!;
output["imageExtension"] = new JsonArray(cases["imageExtension"]!.AsArray().Select(c =>
{
    byte[] bytes = Convert.FromHexString(c![0]!.GetValue<string>());
    // ReadOnlySpan cannot be boxed, so call through a small delegate.
    var del = ext.CreateDelegate<ExtFn>();
    return (JsonNode?)del(bytes, c[1]?.GetValue<string>(), new Uri(c[2]!.GetValue<string>()));
}).ToArray());

string imgDir = Path.Combine(fixtures, "images");
List<string> allImages = Directory.GetFiles(imgDir).OrderBy(f => f, StringComparer.Ordinal).ToList();
output["jpegInfo"] = new JsonArray(allImages.Select(f => JpegReader.TryRead(File.ReadAllBytes(f)) is { } i
    ? (JsonNode?)new JsonObject { ["file"] = Path.GetFileName(f), ["w"] = i.Width, ["h"] = i.Height, ["c"] = i.Components, ["progressive"] = i.IsProgressive }
    : new JsonObject { ["file"] = Path.GetFileName(f) }).ToArray());

// --- packaging ---
string pack = Path.Combine(work, "cs");
Directory.CreateDirectory(pack);
List<string> jpegs = allImages.Where(f => f.Contains("baseline") || f.Contains("wide")).ToList();
await ImagePdfWriter.WriteAsync(jpegs, Path.Combine(pack, "jpeg-only.pdf"));
await ImagePdfWriter.WriteAsync(allImages, Path.Combine(pack, "mixed.pdf"));
ChapterPackager.WriteCbz(allImages, Path.Combine(pack, "(1) all.cbz"));
ChapterPackager.WriteCbz(jpegs, Path.Combine(pack, "(2) jpegs.cbz"));
ChapterPackager.MergeCbzFiles([Path.Combine(pack, "(1) all.cbz"), Path.Combine(pack, "(2) jpegs.cbz")], Path.Combine(pack, "merged.cbz"));
await ChapterPackager.MergeCbzFilesToPdfAsync([Path.Combine(pack, "(2) jpegs.cbz"), Path.Combine(pack, "(2) jpegs.cbz")], Path.Combine(pack, "merged-jpegs.pdf"));
await ChapterPackager.MergeCbzFilesToPdfAsync([Path.Combine(pack, "(1) all.cbz")], Path.Combine(pack, "merged-all.pdf"));
ChapterPackager.WriteStitchedImage(jpegs, Path.Combine(pack, "stitched.png"));
ChapterPackager.WriteStitchedImage(jpegs, Path.Combine(pack, "stitched-small.png"), 1000);
ChapterPackager.WriteStitchedImage(allImages.Where(f => f.EndsWith(".png") || f.EndsWith(".gif") || f.EndsWith(".webp")).ToList(), Path.Combine(pack, "stitched-lossless.png"));

File.WriteAllText(outPath, output.ToJsonString(new JsonSerializerOptions { WriteIndented = true }));

delegate string ExtFn(ReadOnlySpan<byte> bytes, string? contentType, Uri url);
