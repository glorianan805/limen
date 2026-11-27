using System;
using Microsoft.Xna.Framework;
using Microsoft.Xna.Framework.Graphics;

// A finite correctness workload, without input, audio or frame-rate sampling.
class Xna4Sample : Game {
    GraphicsDeviceManager manager;
    BasicEffect effect;
    DateTime started;
    string marker;
    bool marked;
    VertexPositionColor[] vertices = {
        new VertexPositionColor(new Vector3(-0.7f, -0.6f, 0), Color.Red),
        new VertexPositionColor(new Vector3(0, 0.7f, 0), Color.Green),
        new VertexPositionColor(new Vector3(0.7f, -0.6f, 0), Color.Blue)
    };
    Xna4Sample(string markerPath) {
        marker = markerPath;
        manager = new GraphicsDeviceManager(this);
        manager.PreferredBackBufferWidth = 400;
        manager.PreferredBackBufferHeight = 300;
        Window.Title = "Limen XNA 4 correctness sample";
    }
    protected override void LoadContent() {
        if (Type.GetType("Mono.Runtime") != null) throw new Exception("Wine-Mono is not Microsoft .NET");
        effect = new BasicEffect(GraphicsDevice);
        effect.VertexColorEnabled = true;
        started = DateTime.UtcNow;
        Console.WriteLine("XNA_SAMPLE: runtime=" + Environment.Version + " mono=False adapter=" + GraphicsAdapter.DefaultAdapter.Description);
    }
    protected override void Update(GameTime time) {
        if ((DateTime.UtcNow - started).TotalSeconds >= 25) Exit();
        base.Update(time);
    }
    protected override void Draw(GameTime time) {
        GraphicsDevice.Clear(Color.CornflowerBlue);
        GraphicsDevice.RasterizerState = RasterizerState.CullNone;
        foreach (EffectPass pass in effect.CurrentTechnique.Passes) {
            pass.Apply();
            GraphicsDevice.DrawUserPrimitives(PrimitiveType.TriangleList, vertices, 0, 1);
        }
        if (!marked) {
            System.IO.File.WriteAllText(marker, "XNA triangle draw submitted; displayed frame still needs review");
            marked = true;
        }
        base.Draw(time);
    }
    static int Main(string[] args) {
        try {
            if (args.Length != 1) return 2;
            using (Xna4Sample sample = new Xna4Sample(args[0])) sample.Run();
            Console.WriteLine("XNA_SAMPLE: normal finite game-loop exit");
            return 0;
        } catch (Exception error) {
            Console.WriteLine("XNA_SAMPLE: failure=" + error);
            return 1;
        }
    }
}
