using System;
using System.Reflection;
using Microsoft.Win32;

class FrameworkProbe {
    static int Main(string[] args) {
        try {
            bool mono = Type.GetType("Mono.Runtime") != null;
            Console.WriteLine("FRAMEWORK_PROBE:runtime=" + Environment.Version + ":mono=" + mono);
            if (mono) return 2;
            if (args.Length != 1) return 2;
            if (args[0] == "dotnet48") {
                object release = Registry.GetValue(@"HKEY_LOCAL_MACHINE\Software\Microsoft\NET Framework Setup\NDP\v4\Full", "Release", null);
                Console.WriteLine("FRAMEWORK_PROBE:release=" + release);
                if (release == null || Convert.ToInt32(release) < 528040) return 1;
            } else if (args[0] == "xna40") {
                Assembly assembly = Assembly.Load("Microsoft.Xna.Framework, Version=4.0.0.0, Culture=neutral, PublicKeyToken=842cf8be1de50553");
                Console.WriteLine("FRAMEWORK_PROBE:xna=" + assembly.FullName + ":path=" + assembly.Location);
                Type vector = assembly.GetType("Microsoft.Xna.Framework.Vector2", true);
                object value = Activator.CreateInstance(vector, new object[] { 3.0f, 4.0f });
                if (Convert.ToSingle(vector.GetMethod("Length", Type.EmptyTypes).Invoke(value, null)) != 5.0f) return 1;
            } else if (args[0] != "dotnet40") return 2;
            Console.WriteLine("FRAMEWORK_PROBE:api=pass");
            return 0;
        } catch (Exception error) {
            Console.WriteLine("FRAMEWORK_PROBE:failure=" + error);
            return 1;
        }
    }
}
