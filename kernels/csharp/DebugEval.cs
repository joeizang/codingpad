using System.Diagnostics;
using System.Collections;
using System.Reflection.Emit;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.Loader;
using System.Text;
using System.Text.Json;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;

namespace CodingPad.Kernel;

// The debugger's Evaluate box (M9.4). While the script is paused the host calls
// these members through DAP function evaluation, and Roslyn compiles each
// expression here. Only the debug kernel configures it; a normal Run never
// touches this type.
//
// Function evaluation runs on the paused thread with every other managed thread
// suspended and is aborted after 5s, so nothing here may wait on another thread.
//
// netcoredbg matches argument types exactly, with no boxing or upcasts, so locals
// are handed over one at a time: reference types through the `Stash` extension
// (netcoredbg only compares an extension's later arguments by element kind, so one
// overload per kind accepts any reference), value types by assigning them to
// `Box<T>.Value` and calling `Take<T>`.
public interface IDebugCarrier { }

// Whether the Evaluate box is running an expression, so that the kernel can
// label what it writes. Every other managed thread is suspended meanwhile.
// Separate from `DebugEval`, which a normal Run never touches.
internal static class EvaluationOrigin
{
    internal static volatile bool Active;
}

[DebuggerNonUserCode]
public sealed class DebugEval : IDebugCarrier
{
    public static readonly DebugEval Current = new();

    // Empties the slots that would outlive the script. One made for a script type
    // is unloaded with it, and listing it here would keep the script loaded.
    private static readonly List<Action> Slots = [];

    public static class Box<T>
    {
        public static T? Value;

        static Box()
        {
            if (!typeof(T).IsCollectible) Slots.Add(static () => Value = default);
        }
    }

    private const string NoValue = "(no value)";

    private sealed record Script(
        CSharpCompilation Compilation,
        CSharpParseOptions ParseOptions,
        IReadOnlyList<UsingDirectiveSyntax> Usings,
        Assembly Assembly,
        AssemblyLoadContext Context,
        string SourcePath);

    private sealed record Compiled(string Handle, MethodInfo Method, object?[] Values, bool IsVoid, DumpSession Session);

    private Script? script;
    private readonly List<object?> captured = [];
    private DumpSession? session;
    private Compiled? compiled;
    private long compilations;
    // netcoredbg can no longer find extension methods, such as `Stash`, once a
    // module has been unloaded, so no assembly made here may be collected
    // while the script is running.
    private static readonly List<AssemblyLoadContext> Loaded = [];
    private string generation = "";

    internal static void Configure(
        CSharpCompilation compilation,
        CSharpParseOptions parseOptions,
        byte[] image,
        Assembly assembly,
        AssemblyLoadContext context,
        string sourcePath)
    {
        // What the script sees: every global using, and the script's own.
        // Its `#:package` references and globals are in the compilation already.
        var usings = compilation.SyntaxTrees
            .SelectMany(tree => ((CompilationUnitSyntax)tree.GetRoot()).Usings
                .Where(u => tree.FilePath == sourcePath || u.GlobalKeyword.IsKind(SyntaxKind.GlobalKeyword)))
            .ToArray();
        var evaluation = CSharpCompilation.Create(
            FriendName,
            references: compilation.References.Append(MetadataReference.CreateFromImage(image)),
            options: Options(compilation.Options));
        Current.script = new Script(evaluation, parseOptions, usings, assembly, context, sourcePath);
    }

    /// Release captured values and dump handles so the script context can unload.
    internal static void Reset()
    {
        Current.script = null;
        Current.captured.Clear();
        Current.captureSlots.Clear();
        Current.compiled = null;
        EvaluationOrigin.Active = false;
        // An aborted evaluation can stop between filling a slot and `Take<T>`.
        foreach (var empty in Slots) empty();
        Loaded.RemoveAll(context => context is EvaluationContext);
        Current.session?.Dispose();
        Current.session = null;
    }

    private static CSharpCompilationOptions Options(CSharpCompilationOptions options)
    {
        options = options
            .WithOutputKind(OutputKind.DynamicallyLinkedLibrary)
            .WithConcurrentBuild(false)
            .WithNullableContextOptions(NullableContextOptions.Disable)
            .WithGeneralDiagnosticOption(ReportDiagnostic.Default)
            .WithSpecificDiagnosticOptions((IEnumerable<KeyValuePair<string, ReportDiagnostic>>?)null)
            .WithMetadataImportOptions(MetadataImportOptions.All);
        // Like a debugger, the expression may read the script's non-public
        // members. Roslyn has no public switch for this; the runtime half is
        // IgnoresAccessChecksToAttribute in the generated source.
        var flags = typeof(CSharpCompilationOptions).GetProperty("TopLevelBinderFlags", BindingFlags.Instance | BindingFlags.NonPublic);
        var ignore = flags?.PropertyType is { } type ? Enum.Parse(type, "IgnoreAccessibility") : null;
        flags?.SetValue(options, ignore);
        return options;
    }

    /// Compile and run one expression so that the first evaluation at a
    /// breakpoint does not pay for Roslyn's start-up inside the adapter's 5s limit.
    internal static void Warm(IEnumerable<MetadataReference> references, CSharpCompilationOptions options, CSharpParseOptions parseOptions)
    {
        var tree = CSharpSyntaxTree.ParseText(
            "static class CodingPadWarm { public static object Run(System.Collections.Generic.List<int> items) => System.Linq.Enumerable.Select(items, item => new { item }); }",
            parseOptions);
        var compilation = CSharpCompilation.Create("CodingPadWarm", [tree], references, Options(options));
        using var image = new MemoryStream();
        if (!compilation.Emit(image).Success) return;
        var load = new AssemblyLoadContext("CodingPadWarm", isCollectible: true);
        Loaded.Add(load);
        image.Position = 0;
        var value = load.LoadFromStream(image).GetType("CodingPadWarm")!.GetMethod("Run")!.Invoke(null, [new List<int> { 1 }]);
        using var dumps = new DumpSession(0, false);
        JsonSerializer.Serialize(dumps.Node(value));
    }

    /// Start capturing the locals for the next evaluation.
    public int Begin()
    {
        captured.Clear();
        compiled = null;
        EvaluationOrigin.Active = false;
        return 0;
    }

    internal int Hold(object? value)
    {
        captured.Add(value);
        return captured.Count;
    }

    // dncdbg cannot name some generated CLR types in its expression parser.
    // Give it a field with a simple name whose signature has the exact type.
    private readonly Dictionary<Type, FieldInfo> captureSlots = [];
    private int nextCaptureSlot;

    public string PrepareCaptureSlot<T>() => PrepareCaptureSlot(typeof(T));

    public string PrepareThisSlot(string encodedType)
    {
        var type = script?.Assembly.GetType(Decode(encodedType));
        return type is not null ? PrepareCaptureSlot(type) : "";
    }

    private string PrepareCaptureSlot(Type type)
    {
        if (type.IsByRef) type = type.GetElementType()!;
        if (type.IsByRefLike || type.IsPointer) return "";
        if (!captureSlots.TryGetValue(type, out var field))
        {
            var name = "CodingPad.Kernel.CodingPadCaptureSlot" + ++nextCaptureSlot;
            var assembly = new PersistedAssemblyBuilder(new AssemblyName(name), typeof(object).Assembly);
            var module = assembly.DefineDynamicModule(name);
            if (!type.IsVisible)
            {
                var constructor = typeof(IgnoresAccessChecksToAttribute).GetConstructor([typeof(string)])!;
                assembly.SetCustomAttribute(new CustomAttributeBuilder(constructor, [type.Assembly.GetName().Name!]));
            }
            var container = module.DefineType(name, TypeAttributes.Public);
            container.DefineField("Value", type, FieldAttributes.Public | FieldAttributes.Static);
            container.CreateType();
            using var image = new MemoryStream();
            assembly.Save(image);
            image.Position = 0;
            var owner = script?.Context ?? throw new Unavailable("Evaluation is not available here.");
            field = owner.LoadFromStream(image).GetType(name)!.GetField("Value")!;
            field.SetValue(null, null);
            captureSlots.Add(type, field);
        }
        return field.DeclaringType!.FullName + ".Value";
    }

    public int CaptureSlot(string name)
    {
        var field = captureSlots.Values.First(field => field.DeclaringType!.FullName + ".Value" == name);
        var value = field.GetValue(null);
        field.SetValue(null, null);
        return Hold(value);
    }

    public int Capture<T>(T value) => Hold(value);

    public int Take<T>()
    {
        var count = Hold(Box<T>.Value);
        Box<T>.Value = default;
        return count;
    }

    /// `count` items from `start` of the array or `List<T>` that `encodedFields`
    /// leads to from the captured local, copied into an array. Only fields are
    /// read, so none of the script's code runs. Null if that can't be done.
    public object? Page(string encodedFields, int start, int count)
    {
        var value = captured.Count == 1 ? captured[0] : null;
        captured.Clear();
        foreach (var name in Decode(encodedFields).Split('.', StringSplitOptions.RemoveEmptyEntries))
        {
            if (value is null || FieldNamed(value.GetType(), name) is not { } field) return null;
            value = field.GetValue(value);
        }
        var type = value?.GetType();
        var element = type is { IsSZArray: true } ? type.GetElementType()
            : type is { IsGenericType: true } && type.GetGenericTypeDefinition() == typeof(List<>) ? type.GetGenericArguments()[0]
            : null;
        if (element is null) return null;
        var items = (IList)value!;
        var page = Array.CreateInstance(element, Math.Clamp(items.Count - start, 0, count));
        for (var index = 0; index < page.Length; index++) page.SetValue(items[start + index], index);
        return page;
    }

    /// The field that `name` means on `type`, or null if it means something else,
    /// such as a property.
    private static FieldInfo? FieldNamed(Type? type, string name)
    {
        const BindingFlags Declared = BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.DeclaredOnly;
        for (; type is not null; type = type.BaseType)
        {
            if (type.GetMember(name, Declared) is { Length: > 0 } members)
                return members is [FieldInfo field] ? field : null;
        }
        return null;
    }

    // Compiling and running are separate function evaluations, so that the adapter's
    // 5s limit on the script's code does not include Roslyn's time.

    /// Compile `expression` over the captured locals, running none of the
    /// script's code. `locals` is a JSON array of `{name, type, isNull}` in capture
    /// order, with `unreadable` set on those that could not be captured, and
    /// `frame` the paused frame's displayed name, such as `Outer.Inner.Method()`.
    /// Returns base64 JSON holding the handle that `Run` takes.
    public string Compile(string pause, string expression, string locals, string frame) => Reply(() =>
    {
        compiled = null;
        var current = script ?? throw new Unavailable("Evaluation is not available here.");
        if (session is null || generation != pause)
        {
            session?.Dispose();
            session = new DumpSession(long.Parse(pause, System.Globalization.CultureInfo.InvariantCulture), false, current.SourcePath);
            generation = pause;
        }
        var (parameters, unreadable) = Parameters(current, Decode(locals));
        Unwrap(current, parameters);
        var (method, values, isVoid) = Build(current, Decode(expression), parameters, unreadable, Enclosing(current, Decode(frame)));
        var handle = $"{pause}:{++compilations}";
        compiled = new(handle, method, values, isVoid, session);
        return new { ok = true, handle };
    });

    /// Run what `Compile` returned `handle` for, at most once. Returns base64 JSON
    /// holding the dump.
    public string Run(string handle)
    {
        EvaluationOrigin.Active = true;
        try
        {
            return Reply(() =>
            {
                var program = compiled;
                // A stale handle must not discard the current one.
                if (program is null || program.Handle != handle)
                    throw new Unavailable("That evaluation is no longer available. Evaluate the expression again.");
                compiled = null;
                var value = program.Method.Invoke(null, [program.Values]);
                return program.IsVoid
                    ? new { ok = true, message = NoValue }
                    : (object)new { ok = true, node = program.Session.Node(value) };
            });
        }
        finally { EvaluationOrigin.Active = false; }
    }

    /// Expand a lazy node or page of an earlier result from the same pause.
    public string Expand(string pause, string handle, string cursor, int limit) => Reply(() =>
    {
        handle = Decode(handle);
        cursor = Decode(cursor);
        if (session is null || generation != pause || !session.Contains(handle))
            throw new Unavailable("That result is no longer available. Evaluate the expression again.");
        return new { ok = true, node = session.Expand(handle, cursor.Length == 0 ? null : cursor, limit) };
    });

    private static string Decode(string encoded) => Encoding.UTF8.GetString(Convert.FromBase64String(encoded));

    private string Reply(Func<object> action)
    {
        object reply;
        try { reply = action(); }
        catch (Unavailable error) { reply = new { ok = false, message = error.Message }; }
        catch (Exception error)
        {
            while (error is TargetInvocationException { InnerException: { } inner }) error = inner;
            reply = new { ok = false, message = $"{error.GetType().Name}: {Bounded(error.Message)}" };
        }
        finally { captured.Clear(); }
        try { return Convert.ToBase64String(JsonSerializer.SerializeToUtf8Bytes(reply)); }
        catch (Exception error)
        {
            return Convert.ToBase64String(JsonSerializer.SerializeToUtf8Bytes(new { ok = false, message = "Could not show the result: " + Bounded(error.Message) }));
        }
    }

    private static string Bounded(string text) => text.Length <= 10000 ? text : text[..10000] + "…";

    private sealed class Unavailable(string message) : Exception(message);

    // Every expression compiles to the same friend assembly name, so each needs
    // a context of its own that sees the script and its dependencies.
    private sealed class EvaluationContext(Script script) : AssemblyLoadContext(isCollectible: true)
    {
        protected override Assembly? Load(AssemblyName name) =>
            name.Name == script.Assembly.GetName().Name ? script.Assembly : script.Context.LoadFromAssemblyName(name);
    }

    private const string FriendName = "CodingPadDebugEval";

    /// Lets `dynamic` in an expression reach the script's internal types, such
    /// as its anonymous types.
    internal static SyntaxTree FriendTree(CSharpParseOptions options) => CSharpSyntaxTree.ParseText(
        $"[assembly: System.Runtime.CompilerServices.InternalsVisibleTo(\"{FriendName}\")]", options,
        path: "CodingPadDebugEval.cs", encoding: Encoding.UTF8);

    private sealed class Parameter
    {
        public required string Name;
        public required string Type;
        public object? Value;
        /// The value's own type has no C# spelling, so `Type` is only near it.
        public bool Approximate;
    }

    private (List<Parameter>, List<string>) Parameters(Script current, string locals)
    {
        var parameters = new List<Parameter>();
        var unreadable = new List<string>();
        var next = 0;
        using var document = JsonDocument.Parse(locals);
        foreach (var local in document.RootElement.EnumerateArray())
        {
            var name = local.GetProperty("name").GetString()!;
            var declared = local.GetProperty("type").GetString() ?? "";
            if (local.TryGetProperty("unreadable", out var flag) && flag.GetBoolean())
            {
                unreadable.Add(name);
                continue;
            }
            if (local.GetProperty("isNull").GetBoolean())
            {
                parameters.Add(new() { Name = name, Type = declared.Length == 0 ? "dynamic" : declared });
                continue;
            }
            if (next >= captured.Count) throw new Unavailable("Could not read the local variables. Try again.");
            var value = captured[next++];
            var parameter = Variable(current, name, value, declared.Length == 0 ? "dynamic" : declared);
            // A nullable local boxes to its underlying value.
            if (value is ValueType && declared.EndsWith('?')) parameter.Type += "?";
            parameters.Add(parameter);
        }
        if (next != captured.Count) throw new Unavailable("Could not read the local variables. Try again.");
        return (parameters, unreadable);
    }

    private static Parameter Variable(Script current, string name, object? value, string declared) => new()
    {
        Name = name,
        Type = value is null ? declared : TypeName(value.GetType(), current.Assembly),
        Value = value,
        Approximate = value is not null && Name(value.GetType(), current.Assembly) is null,
    };

    // In a lambda or local function that shares variables with its method,
    // `this` can be the compiler's closure object. Its fields are those variables.
    private static void Unwrap(Script current, List<Parameter> parameters)
    {
        var closure = parameters.FirstOrDefault(p => p.Name == "this" && IsClosure(p.Value?.GetType()));
        if (closure is null) return;
        parameters.Remove(closure);
        Fields(closure.Value!);

        void Fields(object holder)
        {
            const BindingFlags all = BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance;
            foreach (var field in holder.GetType().GetFields(all))
            {
                var value = field.GetValue(holder);
                if (IsClosure(field.FieldType))
                {
                    if (value is not null) Fields(value);
                    continue;
                }
                var name = field.Name.EndsWith("__this", StringComparison.Ordinal) ? "this" : field.Name;
                if ((name != "this" && !SyntaxFacts.IsValidIdentifier(name)) || parameters.Any(p => p.Name == name)) continue;
                parameters.Add(Variable(current, name, value, Name(field.FieldType, current.Assembly) ?? "dynamic"));
            }
        }
    }

    private static bool IsClosure(Type? type) => type?.Name.StartsWith("<>c__DisplayClass", StringComparison.Ordinal) == true;

    /// The script types around the paused frame, innermost first.
    private static List<string> Enclosing(Script current, string frame)
    {
        // `Outer.Inner.Method<int>()` and `Outer.Method <lambda>` start with
        // their types; top-level frames don't.
        var end = frame.IndexOf('(');
        var name = WithoutArguments(end < 0 ? frame : frame[..end]);
        Type? found = null;
        var length = 0;
        Type?[] types;
        // A type the script never loads may need something that is missing.
        try { types = current.Assembly.GetTypes(); }
        catch (ReflectionTypeLoadException error) { types = error.Types; }
        foreach (var type in types.OfType<Type>())
        {
            var prefix = type.FullName?.Replace('+', '.') + ".";
            if (prefix.Length > length && name.StartsWith(prefix, StringComparison.Ordinal))
                (found, length) = (type, prefix.Length);
        }
        var names = new List<string>();
        for (; found is not null; found = found.DeclaringType)
            if (!found.IsGenericType && Name(found, current.Assembly) is { } spelled)
                names.Add(spelled);
        return names;

        static string WithoutArguments(string text)
        {
            var result = new StringBuilder();
            var depth = 0;
            foreach (var character in text)
            {
                if (character == '<') depth++;
                else if (character == '>') depth--;
                else if (depth == 0) result.Append(character);
            }
            return result.ToString();
        }
    }

    // ---- static types for captured values ----

    private static string TypeName(Type type, Assembly scriptAssembly)
    {
        if (Name(type, scriptAssembly) is { } name) return name;
        if (type.IsArray)
            return type.GetElementType()!.IsValueType ? "dynamic" : "dynamic[" + new string(',', type.GetArrayRank() - 1) + "]";
        // Private iterators and the like: use what a caller could declare.
        var sequence = type.GetInterfaces().FirstOrDefault(i => i.IsGenericType && i.GetGenericTypeDefinition() == typeof(IEnumerable<>));
        if (sequence is not null)
        {
            var item = sequence.GetGenericArguments()[0];
            if (Name(item, scriptAssembly) is { } itemName) return $"global::System.Collections.Generic.IEnumerable<{itemName}>";
            if (!item.IsValueType) return "global::System.Collections.Generic.IEnumerable<dynamic>";
        }
        for (var parent = type.BaseType; parent is not null && parent != typeof(object) && parent != typeof(ValueType); parent = parent.BaseType)
            if (Name(parent, scriptAssembly) is { } parentName) return parentName;
        return "dynamic";
    }

    /// The C# spelling of a type, or null when source code cannot name it.
    private static string? Name(Type type, Assembly scriptAssembly)
    {
        if (type.IsArray)
            return Name(type.GetElementType()!, scriptAssembly) is { } element
                ? element + "[" + new string(',', type.GetArrayRank() - 1) + "]"
                : null;
        if (type.IsPointer || type.IsByRef || type.IsGenericParameter) return null;
        var definition = type.IsGenericType ? type.GetGenericTypeDefinition() : type;
        if (definition.FullName is not { } full || full.Contains('<')) return null;
        if (!type.IsVisible && definition.Assembly != scriptAssembly && type.GetGenericArguments().Length == 0) return null;
        if (type.IsGenericType && definition.Assembly != scriptAssembly && !definition.IsVisible) return null;
        var arguments = type.GetGenericArguments();
        var used = 0;
        var text = new StringBuilder("global::");
        var parts = full.Split('+');
        for (var index = 0; index < parts.Length; index++)
        {
            if (index > 0) text.Append('.');
            var part = parts[index];
            var tick = part.IndexOf('`');
            if (tick < 0) { text.Append(part); continue; }
            var count = int.Parse(part[(tick + 1)..], System.Globalization.CultureInfo.InvariantCulture);
            var names = arguments.Skip(used).Take(count).Select(argument => Name(argument, scriptAssembly)).ToArray();
            if (names.Any(name => name is null)) return null;
            used += count;
            text.Append(part[..tick]).Append('<').Append(string.Join(", ", names)).Append('>');
        }
        return text.ToString();
    }

    // ---- compile ----

    private const string ThisName = "__this";
    private const string Entry = "CodingPadExpression";

    private (MethodInfo, object?[], bool) Build(
        Script current, string text, List<Parameter> parameters, List<string> unreadable, List<string> enclosing)
    {
        var expression = SyntaxFactory.ParseExpression(text.Trim().TrimEnd(';'), options: current.ParseOptions, consumeFullText: true);
        if (expression.GetDiagnostics().FirstOrDefault(d => d.Severity == DiagnosticSeverity.Error) is { } invalid)
            throw new Unavailable($"{invalid.Id}: {invalid.GetMessage()}");
        if (expression.DescendantNodesAndSelf().Any(node => node is AwaitExpressionSyntax))
            throw new Unavailable("await can't be used while paused: other threads are stopped.");
        var self = parameters.FirstOrDefault(p => p.Name == "this");
        expression = (ExpressionSyntax)new ThisRewriter().Visit(expression);
        if (self is not null) self.Name = ThisName;
        var missing = unreadable.Select(name => name == "this" ? ThisName : name)
            .Where(name => parameters.All(p => p.Name != name))
            .ToList();

        var isVoid = false;
        var scoped = false;
        string? first = null;
        // Each pass repairs one kind of failure: a void expression, a member of
        // `this` or of the paused class written bare, or a local whose type has
        // no C# spelling.
        for (var attempt = 0; ; attempt++)
        {
            var (compilation, method) = Generate(current, expression, parameters, missing, scoped ? enclosing : [], isVoid);
            CheckLocals(compilation, method, parameters);
            using var image = new MemoryStream();
            var result = compilation.Emit(image);
            if (result.Success)
            {
                image.Position = 0;
                var context = new EvaluationContext(current);
                Loaded.Add(context);
                var assembly = context.LoadFromStream(image);
                return (assembly.GetType(Entry)!.GetMethod("Run")!, parameters.Select(p => p.Value).ToArray(), isVoid);
            }
            var errors = result.Diagnostics.Where(d => d.Severity == DiagnosticSeverity.Error).ToArray();
            if (attempt < 20)
            {
                if (!isVoid && errors.Any(d => d.Id == "CS0029") && IsVoid(compilation, method))
                {
                    isVoid = true;
                    continue;
                }
                if (self is not null && QualifyMember(expression, method, errors, self) is { } qualified)
                {
                    expression = qualified;
                    continue;
                }
                if (!scoped && enclosing.Count > 0 && errors.Any(d => d.Id is "CS0103" or "CS0246"))
                {
                    scoped = true;
                    continue;
                }
                var declarations = method.Body!.Statements.OfType<LocalDeclarationStatementSyntax>()
                    .Take(parameters.Count).ToArray();
                var retyped = false;
                for (var index = 0; index < declarations.Length; index++)
                    if (parameters[index].Value is null && parameters[index].Type != "dynamic" &&
                        errors.Any(d => declarations[index].Span.Contains(d.Location.SourceSpan)))
                    {
                        parameters[index].Type = "dynamic";
                        retyped = true;
                    }
                if (retyped) continue;
            }
            var message = string.Join("\n", errors.Take(3).Select(d => $"{d.Id}: {d.GetMessage().Replace(ThisName, "this")}"));
            var vague = parameters.Where(p => p.Approximate && p.Type != "dynamic" && UsesOwnMember(expression, p)).ToArray();
            if (attempt < 20 && vague.Length > 0)
            {
                // `List<anonymous>.Count` needs the runtime binder.
                first ??= message;
                foreach (var parameter in vague) parameter.Type = "dynamic";
                continue;
            }
            throw new Unavailable(first ?? message);
        }
    }

    private static bool UsesOwnMember(ExpressionSyntax expression, Parameter parameter)
    {
        var type = parameter.Value!.GetType();
        return expression.DescendantNodesAndSelf().Any(node => node switch
        {
            MemberAccessExpressionSyntax { Expression: IdentifierNameSyntax target } access =>
                target.Identifier.ValueText == parameter.Name && type.GetMember(access.Name.Identifier.ValueText).Length > 0,
            ElementAccessExpressionSyntax { Expression: IdentifierNameSyntax target } =>
                target.Identifier.ValueText == parameter.Name && type.GetDefaultMembers().Length > 0,
            _ => false
        });
    }

    // The captured values become typed locals rather than parameters, so that a
    // script's internal or private types need no accessible signature. A local
    // that could not be read is declared too, so that its name never binds to a
    // member or type instead; `CheckLocals` refuses any use of it.
    private static (CSharpCompilation, MethodDeclarationSyntax) Generate(
        Script current, ExpressionSyntax expression, List<Parameter> parameters, List<string> unreadable,
        List<string> statics, bool isVoid)
    {
        var body = new StringBuilder("public static object Run(object[] __values) {\n");
        for (var index = 0; index < parameters.Count; index++)
        {
            var (declared, local) = (parameters[index].Type, Escape(parameters[index].Name));
            body.Append($"{declared} {local} = ({declared})__values[{index}];\n");
        }
        foreach (var name in unreadable) body.Append($"object {Escape(name)} = null;\n");
        body.Append(isVoid ? "_0_; return null; }" : "return _0_; }");
        var method = (MethodDeclarationSyntax)SyntaxFactory.ParseMemberDeclaration(body.ToString(), options: current.ParseOptions)!;
        var hole = method.DescendantNodes().OfType<IdentifierNameSyntax>().Single(n => n.Identifier.Text == "_0_");
        method = method.ReplaceNode(hole, expression.WithoutTrivia());
        var type = SyntaxFactory.ClassDeclaration(Entry)
            .AddModifiers(SyntaxFactory.Token(SyntaxKind.InternalKeyword), SyntaxFactory.Token(SyntaxKind.StaticKeyword))
            .AddAttributeLists(SyntaxFactory.AttributeList(SyntaxFactory.SingletonSeparatedList(
                SyntaxFactory.Attribute(SyntaxFactory.ParseName("global::System.Diagnostics.DebuggerNonUserCode")))))
            .AddMembers(method);
        var usings = current.Usings.Select(u => u.WithoutTrivia().WithGlobalKeyword(default))
            .Concat(statics.Select(name => SyntaxFactory.UsingDirective(SyntaxFactory.ParseName(name))
                .WithStaticKeyword(SyntaxFactory.Token(SyntaxKind.StaticKeyword))))
            .ToArray();
        var unit = SyntaxFactory.CompilationUnit().AddUsings(usings).AddMembers(type).NormalizeWhitespace();
        var access = SyntaxFactory.ParseSyntaxTree(
            $"[assembly: System.Runtime.CompilerServices.IgnoresAccessChecksTo(\"{current.Assembly.GetName().Name}\")]\n" +
            "namespace System.Runtime.CompilerServices { [System.AttributeUsage(System.AttributeTargets.Assembly, AllowMultiple = true)] internal sealed class IgnoresAccessChecksToAttribute : System.Attribute { public IgnoresAccessChecksToAttribute(string name) { } } }",
            current.ParseOptions);
        var tree = CSharpSyntaxTree.Create(unit, current.ParseOptions);
        var compilation = current.Compilation.AddSyntaxTrees(access, tree);
        return (compilation, tree.GetRoot().DescendantNodes().OfType<MethodDeclarationSyntax>().Single());
    }

    private static string Escape(string name) =>
        SyntaxFacts.GetKeywordKind(name) == SyntaxKind.None ? name : "@" + name;

    private static bool IsVoid(CSharpCompilation compilation, MethodDeclarationSyntax method) =>
        method.Body!.Statements.Last() is ReturnStatementSyntax { Expression: { } value } &&
        compilation.GetSemanticModel(method.SyntaxTree).GetTypeInfo(value).Type?.SpecialType == SpecialType.System_Void;

    private static ExpressionSyntax? QualifyMember(
        ExpressionSyntax expression, MethodDeclarationSyntax method, Diagnostic[] errors, Parameter self)
    {
        if (self.Value is null) return null;
        foreach (var error in errors.Where(d => d.Id == "CS0103"))
        {
            if (method.FindNode(error.Location.SourceSpan, getInnermostNodeForTie: true) is not IdentifierNameSyntax missing) continue;
            var name = missing.Identifier.ValueText;
            const BindingFlags all = BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.Static | BindingFlags.FlattenHierarchy;
            var member = self.Value.GetType().GetMember(name, all).FirstOrDefault();
            if (member is null) continue;
            var isStatic = member is FieldInfo { IsStatic: true } or MethodInfo { IsStatic: true } ||
                member is PropertyInfo property && property.GetAccessors(true)[0].IsStatic;
            var owner = isStatic ? self.Type : ThisName;
            var target = expression.DescendantNodesAndSelf().OfType<IdentifierNameSyntax>()
                .Where(node => node.Identifier.ValueText == name && !(node.Parent is MemberAccessExpressionSyntax access && access.Name == node))
                .ToArray();
            if (target.Length == 0) continue;
            return expression.ReplaceNodes(target, (node, _) => SyntaxFactory.ParseExpression($"{owner}.{node.Identifier.Text}"));
        }
        return null;
    }

    /// Refuse what the generated locals cannot stand in for. Names are resolved by
    /// Roslyn, so a lambda's own local, a member or a string is not mistaken for
    /// one of the frame's.
    private static void CheckLocals(CSharpCompilation compilation, MethodDeclarationSyntax method, List<Parameter> parameters)
    {
        var model = compilation.GetSemanticModel(method.SyntaxTree);
        // The frame's locals: first those with a value, then the unreadable ones.
        var locals = method.Body!.Statements.OfType<LocalDeclarationStatementSyntax>()
            .Select(statement => model.GetDeclaredSymbol(statement.Declaration.Variables[0]))
            .ToList();
        var expression = method.Body.Statements.Last();
        ISymbol? Symbol(SyntaxNode node)
        {
            var info = model.GetSymbolInfo(node);
            return info.Symbol ?? info.CandidateSymbols.FirstOrDefault();
        }
        int Local(SyntaxNode node)
        {
            var symbol = Symbol(node);
            return locals.FindIndex(local => SymbolEqualityComparer.Default.Equals(local, symbol));
        }

        foreach (var name in expression.DescendantNodes().OfType<IdentifierNameSyntax>())
            if (Local(name) >= parameters.Count)
                throw new Unavailable($"Could not read the local '{Spelled(name)}', so nothing was run. " +
                    "Span<T> and other ref structs, and nint, can't be read while debugging.");

        // The frame local whose copy `value` is stored in: a local holding a
        // value, or a struct reached from one without passing through a
        // reference. Writing there never reaches the paused script.
        IdentifierNameSyntax? CopyOf(ExpressionSyntax value)
        {
            value = Unwrapped(value);
            if (value is IdentifierNameSyntax name)
            {
                var index = Local(name);
                // The value decides: its static type may be `dynamic`.
                return index >= 0 && parameters[index].Value is ValueType ? name : null;
            }
            if (model.GetTypeInfo(value).Type?.IsValueType != true) return null;
            // A static or `ref` member is stored somewhere else.
            if (Symbol(value) is { IsStatic: true } or IFieldSymbol { RefKind: not RefKind.None } or
                IPropertySymbol { RefKind: not RefKind.None }) return null;
            return Receiver(value) is { } receiver ? CopyOf(receiver) : null;
        }

        // Locals are passed by value, so writing one, or part of one, would look
        // like it worked and change nothing in the paused script.
        foreach (var node in expression.DescendantNodes())
        {
            if (node is InvocationExpressionSyntax invocation)
            {
                CheckCall(invocation);
                continue;
            }
            var target = node switch
            {
                AssignmentExpressionSyntax assignment => assignment.Left,
                PrefixUnaryExpressionSyntax prefix when prefix.Kind() is SyntaxKind.PreIncrementExpression or SyntaxKind.PreDecrementExpression => prefix.Operand,
                PostfixUnaryExpressionSyntax postfix when postfix.Kind() is SyntaxKind.PostIncrementExpression or SyntaxKind.PostDecrementExpression => postfix.Operand,
                ArgumentSyntax argument when argument.RefKindKeyword.Kind() is SyntaxKind.RefKeyword or SyntaxKind.OutKeyword => argument.Expression,
                _ => null
            };
            if (target is null) continue;
            foreach (var written in Targets(target))
            {
                if (written is IdentifierNameSyntax)
                {
                    if (Local(written) >= 0)
                        throw new Unavailable($"Changing the local variable '{Spelled(written)}' isn't supported while paused.");
                    continue;
                }
                if (Receiver(written) is not { } receiver || CopyOf(receiver) is not { } local) continue;
                var stored = Symbol(written) switch
                {
                    IFieldSymbol field => !field.IsStatic && field.RefKind == RefKind.None,
                    // A `readonly` setter can't change the struct itself, so it
                    // writes through to something shared, as `ArraySegment<T>` does.
                    IPropertySymbol property => !property.IsStatic && property.SetMethod is { IsReadOnly: false },
                    IEventSymbol @event => !@event.IsStatic,
                    // An inline array's element, or a member bound at run time.
                    null => written is ElementAccessExpressionSyntax ||
                        model.GetTypeInfo(receiver).Type?.TypeKind == TypeKind.Dynamic,
                    _ => false
                };
                if (stored)
                    throw new Unavailable($"Changing '{Source(written)}' would only affect a copy of '{Spelled(local)}', so nothing was run.");
            }
        }

        // A method that isn't `readonly` may change the struct it is called on.
        void CheckCall(InvocationExpressionSyntax invocation)
        {
            if (invocation.Expression is not (MemberAccessExpressionSyntax or MemberBindingExpressionSyntax) ||
                Symbol(invocation.Expression) is not IMethodSymbol called ||
                Receiver(invocation.Expression) is not { } receiver)
                return;
            var mutates = called.ReducedFrom is { } extension
                ? extension.Parameters[0].RefKind == RefKind.Ref
                : !called.IsStatic && !called.IsReadOnly && called.ContainingType.IsValueType &&
                    // Not marked `readonly` on tuples and most structs, but by
                    // contract they change nothing.
                    called.Name is not ("ToString" or "Equals" or "GetHashCode" or "CompareTo");
            if (mutates && CopyOf(receiver) is { } local)
                throw new Unavailable($"'{called.Name}' could change '{Source(receiver)}', but it would only affect a copy of " +
                    $"'{Spelled(local)}', so nothing was run. If it changes nothing, cast to run it on the copy: " +
                    $"(({called.ReceiverType!.ToMinimalDisplayString(model, invocation.SpanStart)}){Source(receiver)}).{called.Name}(…)");
        }

        static string Spelled(SyntaxNode node)
        {
            var name = ((IdentifierNameSyntax)node).Identifier.ValueText;
            return name == ThisName ? "this" : name;
        }

        static string Source(SyntaxNode node) => node.ToString().Replace(ThisName, "this");

        // What a member or element is taken from, including after `?.`.
        static ExpressionSyntax? Receiver(ExpressionSyntax member) => member switch
        {
            MemberAccessExpressionSyntax access => access.Expression,
            ElementAccessExpressionSyntax element => element.Expression,
            MemberBindingExpressionSyntax or ElementBindingExpressionSyntax => member.Ancestors()
                .OfType<ConditionalAccessExpressionSyntax>()
                .FirstOrDefault(access => access.WhenNotNull.Span.Contains(member.Span))?.Expression,
            _ => null
        };

        // `x`, `(x)` and `x!`.
        static ExpressionSyntax Unwrapped(ExpressionSyntax value) => value switch
        {
            ParenthesizedExpressionSyntax parentheses => Unwrapped(parentheses.Expression),
            PostfixUnaryExpressionSyntax { RawKind: (int)SyntaxKind.SuppressNullableWarningExpression } suppressed => Unwrapped(suppressed.Operand),
            _ => value
        };

        // What is written: the target, or each part of `(x, y.z)`.
        static IEnumerable<ExpressionSyntax> Targets(ExpressionSyntax target) => Unwrapped(target) switch
        {
            TupleExpressionSyntax tuple => tuple.Arguments.SelectMany(argument => Targets(argument.Expression)),
            var single => [single]
        };
    }

    private sealed class ThisRewriter : CSharpSyntaxRewriter
    {
        public override SyntaxNode VisitThisExpression(ThisExpressionSyntax node) =>
            SyntaxFactory.IdentifierName(ThisName).WithTriviaFrom(node);
    }
}

[DebuggerNonUserCode]
public static class DebugCarrierExtensions
{
    // One overload per reference element kind. The declared type of `value` is
    // not the runtime type: only ever treat it as an object.
    public static int Stash(this IDebugCarrier carrier, DebugEval value) => Hold(carrier, value);
    public static int Stash(this IDebugCarrier carrier, string value) => Hold(carrier, value);
    public static int Stash(this IDebugCarrier carrier, object[] value) => Hold(carrier, value);
    public static int Stash(this IDebugCarrier carrier, int[,] value) => Hold(carrier, value);

    public static int CodingPadCapture(this IEnumerable value) => DebugEval.Current.Hold(value);

    private static int Hold(IDebugCarrier carrier, object? value) => ((DebugEval)carrier).Hold(value);
}
