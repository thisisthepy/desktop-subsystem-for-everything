// A stand-in for `dsl` with made-up distributions, for looking at the settings app without DSL: it keeps
// what it is told in state.json beside it, and does nothing else. The Windows PowerShell that compiles it
// knows C# 5.
using System;
using System.Collections;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Web.Script.Serialization;

static class StandIn
{
    static readonly string State = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "state.json");
    static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = int.MaxValue };

    static Dictionary<string, object> Read()
    {
        // The other program may be writing it.
        for (var tries = 0; ; tries++)
        {
            try
            {
                return Json.Deserialize<Dictionary<string, object>>(File.ReadAllText(State));
            }
            catch (IOException)
            {
                if (tries == 50) throw;
                Thread.Sleep(20);
            }
        }
    }

    static void Write(Dictionary<string, object> state)
    {
        for (var tries = 0; ; tries++)
        {
            try
            {
                File.WriteAllText(State, Json.Serialize(state));
                return;
            }
            catch (IOException)
            {
                if (tries == 50) throw;
                Thread.Sleep(20);
            }
        }
    }

    static List<Dictionary<string, object>> All(Dictionary<string, object> of, string name)
    {
        return ((ArrayList)of[name]).Cast<Dictionary<string, object>>().ToList();
    }

    static void Follow()
    {
        var changed = new AutoResetEvent(true);
        new Thread(() =>
        {
            while (Console.Read() >= 0) { }
            Environment.Exit(0);
        }) { IsBackground = true }.Start();
        using (var watch = new FileSystemWatcher(Path.GetDirectoryName(State), "state.json"))
        {
            watch.Changed += (sender, e) => changed.Set();
            watch.EnableRaisingEvents = true;
            var last = "";
            while (changed.WaitOne())
            {
                string line;
                try
                {
                    line = Json.Serialize(Read());
                }
                catch (ArgumentException)
                {
                    // It is half written, and another change comes.
                    continue;
                }
                if (line == last) continue;
                last = line;
                Console.WriteLine(line);
                Console.Out.Flush();
            }
        }
    }

    static int Main(string[] words)
    {
        var output = new StreamWriter(Console.OpenStandardOutput(), new System.Text.UTF8Encoding(false)) { AutoFlush = true };
        Console.SetOut(output);
        if (words.Length > 1 && words[0] == "settings")
        {
            Follow();
            return 0;
        }
        if (words.Length == 0) return 1;
        if (words[0] == "--version")
        {
            Console.WriteLine("DSL 0.1.0\nkernel 6.18.2-dsl");
            return 0;
        }
        var state = Read();
        var instances = All(state, "instances");
        var id = words.Last();
        var one = instances.FirstOrDefault(instance => words.Contains((string)instance["id"]));
        switch (words[0])
        {
            case "status":
                Console.WriteLine("{\"distributions\":[{\"disk_bytes\":3650722201,\"memory\":"
                    + ((string)one["state"] == "running"
                        ? "{\"private_kb\":187392,\"shared_kb\":61440,\"anonymous_kb\":163840,\"file_kb\":84992}" : "null")
                    + ",\"desktops\":[{\"name\":\"Zorin OS 18 Core\",\"disk_bytes\":2147483648,\"memory\":null}]}]}");
                return 0;
            case "update":
                Thread.Sleep(1500);
                Console.WriteLine("{\"version\":\"0.1.0\",\"newer\":null}");
                return 0;
            case "install":
                new Thread(() =>
                {
                    while (Console.Read() >= 0) { }
                    Environment.Exit(1);
                }) { IsBackground = true }.Start();
                Thread.Sleep(1000);
                for (var percent = 0; percent <= 100; percent += 2)
                {
                    Console.WriteLine("{\"percent\":" + percent + "}");
                    Thread.Sleep(120);
                }
                Thread.Sleep(2000);
                state = Read();
                var offers = All(state, "offered");
                var offer = offers.First(offered => (string)offered["id"] == id);
                state["offered"] = offers.Where(offered => offered != offer).ToList();
                state["instances"] = All(state, "instances").Concat(new[] { (Dictionary<string, object>)offer["first"] }).ToList();
                state["guided"] = true;
                break;
            case "guided":
                if (one == null) state["guided"] = true;
                else one["guided"] = true;
                break;
            case "start":
            case "stop":
                one["state"] = words[0] == "start" ? "starting" : "stopping";
                Write(state);
                Thread.Sleep(1500);
                one["state"] = words[0] == "start" ? "running" : "stopped";
                break;
            case "remove":
                Thread.Sleep(1500);
                state["instances"] = instances.Where(instance => instance != one).ToList();
                break;
            case "set-default":
                instances.ForEach(instance => instance["default"] = instance == one);
                break;
            case "set-up-user":
                if (words.Length == 3)
                {
                    Console.ReadLine();
                    Thread.Sleep(1000);
                    All(one, "options").First(option => (string)option["name"] == "default-user")["value"] = words[2];
                }
                break;
            case "option":
                foreach (var option in All(one, "options").Where(option => (string)option["name"] == words[2]))
                {
                    option["value"] = words[3] == "--reset" ? "" : words[3];
                }
                break;
            case "share":
                foreach (var share in All(one, "shares").Where(share => (string)share["name"] == words[2]))
                {
                    share["on"] = words[3] == "on";
                }
                break;
            case "open-terminal":
            case "port":
            case "features":
                break;
            default:
                Thread.Sleep(1500);
                Console.Error.WriteLine("dsl: this is a stand-in, which does not know: " + string.Join(" ", words));
                return 1;
        }
        Write(state);
        return 0;
    }
}
