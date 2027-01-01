using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Dsx.Settings.Core;

/// <summary>What a subsystem's program says of its installed systems, one line of JSON.</summary>
public sealed record Report(
    [property: JsonPropertyName("version")] string Version,
    [property: JsonPropertyName("unreachable")] bool Unreachable,
    [property: JsonPropertyName("instances")] IReadOnlyList<Instance> Instances,
    [property: JsonPropertyName("offered")] IReadOnlyList<Offered>? Offered = null,
    [property: JsonPropertyName("guided")] bool Guided = true,
    [property: JsonPropertyName("offered_user")] string OfferedUser = "")
{
    public static Report Parse(string line) =>
        JsonSerializer.Deserialize<Report>(line) ?? throw new JsonException("an empty report");
}

/// <summary>A system that can be installed: how many bytes come to this computer for it, whether the rest of
/// it comes piece by piece, and what it begins with.</summary>
public sealed record Offered(
    [property: JsonPropertyName("id")] string Id,
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("default")] bool Default,
    [property: JsonPropertyName("download")] long Download,
    [property: JsonPropertyName("in_pieces")] bool InPieces,
    [property: JsonPropertyName("first")] Instance First);

/// <summary>One installed system.</summary>
public sealed record Instance(
    [property: JsonPropertyName("id")] string Id,
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("sandbox")] bool Sandbox,
    [property: JsonPropertyName("default")] bool Default,
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("problem")] string Problem,
    [property: JsonPropertyName("options")] IReadOnlyList<Option> Options,
    [property: JsonPropertyName("shares")] IReadOnlyList<Share> Shares,
    [property: JsonPropertyName("folders")] IReadOnlyList<string> Folders,
    [property: JsonPropertyName("ports")] IReadOnlyList<Port> Ports,
    [property: JsonPropertyName("features")] Features? Features = null,
    [property: JsonPropertyName("desktops")] IReadOnlyList<Desktop>? Desktops = null,
    [property: JsonPropertyName("location")] string Location = "",
    [property: JsonPropertyName("limit")] long? Limit = null,
    [property: JsonPropertyName("guided")] bool Guided = true,
    [property: JsonPropertyName("disks")] IReadOnlyList<AttachedDisk>? Disks = null);

/// <summary>A disk of the computer's, or the file of one, that a system has while it runs.</summary>
public sealed record AttachedDisk(
    [property: JsonPropertyName("disk")] string Disk,
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("places")] IReadOnlyList<string> Places)
{
    /// <summary>Where the system has it: what of it is mounted, or the disk itself.</summary>
    public string Where => Places.Count > 0 ? string.Join(", ", Places) : $"/dev/{Name}";
}

/// <summary>A desktop that a system has or can have. It shares the system's kernel. One that keeps the
/// system's programs is a part of it, and any other has files and a state of its own.</summary>
public sealed record Desktop(
    [property: JsonPropertyName("id")] string Id,
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("recommended")] bool Recommended,
    [property: JsonPropertyName("added")] bool Added,
    [property: JsonPropertyName("keeps_programs")] bool KeepsPrograms,
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("problem")] string Problem,
    [property: JsonPropertyName("notice")] IReadOnlyDictionary<string, string>? Notice = null)
{
    /// <summary>What has to be known of it before it is added, as the subsystem's program says it in the
    /// app's language, or in English; null when there is nothing.</summary>
    public string? NoticeIn(string language) =>
        Notice is null ? null : Notice.TryGetValue(language, out var own) || Notice.TryGetValue("en", out own) ? own : null;
}

/// <summary>What a system comes with, piece by piece: its features, and how they go. A system that was
/// installed whole says nothing of them.</summary>
public sealed record Features(
    [property: JsonPropertyName("always")] long Always,
    [property: JsonPropertyName("shared")] long Shared,
    [property: JsonPropertyName("options")] IReadOnlyList<Option> Options,
    [property: JsonPropertyName("features")] IReadOnlyList<Feature> All,
    [property: JsonPropertyName("offline")] Offline Offline);

/// <summary>Whether everything is to be on this computer, for use without the internet, and how many of its
/// bytes are.</summary>
public sealed record Offline(
    [property: JsonPropertyName("on")] bool On,
    [property: JsonPropertyName("here")] long Here,
    [property: JsonPropertyName("whole")] long Whole);

/// <summary>A feature of a system: a package it comes with. Its state is "none", "as used", "all" or
/// "always"; the sizes are in bytes.</summary>
public sealed record Feature(
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("chosen")] bool Chosen,
    [property: JsonPropertyName("size")] long Size,
    [property: JsonPropertyName("frees")] long Frees,
    [property: JsonPropertyName("comes")] long Comes,
    [property: JsonPropertyName("last_used")] string? LastUsed);

/// <summary>A setting of a system: a switch, which is "on" or "off", or a text.</summary>
public sealed record Option(
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("switch")] bool IsSwitch,
    [property: JsonPropertyName("value")] string Value);

/// <summary>The host's drives or one of its standard folders, and whether the system sees it.</summary>
public sealed record Share(
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("on")] bool On);

/// <summary>A port of a system, and where the host's programs reach it. It is of TCP where nothing says
/// that it is of UDP.</summary>
public sealed record Port(
    [property: JsonPropertyName("port")] int Number,
    [property: JsonPropertyName("program")] string Program,
    [property: JsonPropertyName("listening")] bool Listening,
    [property: JsonPropertyName("open")] bool Open,
    [property: JsonPropertyName("host_port")] int HostPort,
    [property: JsonPropertyName("taken")] bool Taken,
    [property: JsonPropertyName("changeable")] bool Changeable,
    [property: JsonPropertyName("udp")] bool Udp = false)
{
    /// <summary>What tells it from the others of its system, and the word a subsystem's program knows it
    /// by.</summary>
    [JsonIgnore]
    public string Word => Number.ToString(CultureInfo.InvariantCulture) + (Udp ? "/udp" : "");
}
