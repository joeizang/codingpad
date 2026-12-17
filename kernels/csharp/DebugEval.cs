using System.Diagnostics;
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
// these members through netcoredbg function evaluation, and Roslyn compiles each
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

    private Script? script;
    private readonly List<object?> captured = [];
    private DumpSession? session;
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
    /// breakpoint does not pay for Roslyn's start-up inside netcoredbg's 5s limit.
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
        return 0;
    }

    internal int Hold(object? value)
    {
        captured.Add(value);
        return captured.Count;
    }

    public int Take<T>()
    {
        var count = Hold(Box<T>.Value);
        Box<T>.Value = default;
        return count;
    }

    /// Run `expression` over the captured locals. `locals` is a JSON array of
    /// `{name, type, isNull}` in capture order, and `frame` the paused frame's
    /// displayed name, such as `Outer.Inner.Method()`. Returns base64 JSON.
    public string Evaluate(string pause, string expression, string locals, string frame) => Reply(() =>
    {
        var current = script ?? throw new Unavailable("Evaluation is not available here.");
        if (session is null || generation != pause)
        {
            session?.Dispose();
            session = new DumpSession(long.Parse(pause, System.Globalization.CultureInfo.InvariantCulture), false, current.SourcePath);
            generation = pause;
        }
        var parameters = Parameters(current, locals);
        Unwrap(current, parameters);
        var value = Run(current, expression, parameters, Enclosing(current, frame), out var isVoid);
        return isVoid ? new { ok = true, message = NoValue } : (object)new { ok = true, node = session.Node(value) };
    });

    /// Expand a lazy node or page of an earlier result from the same pause.
    public string Expand(string pause, string handle, string cursor, int limit) => Reply(() =>
    {
        if (session is null || generation != pause || !session.Contains(handle))
            throw new Unavailable("That result is no longer available. Evaluate the expression again.");
        return new { ok = true, node = session.Expand(handle, cursor.Length == 0 ? null : cursor, limit) };
    });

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

    private List<Parameter> Parameters(Script current, string locals)
    {
        var parameters = new List<Parameter>();
        var next = 0;
        using var document = JsonDocument.Parse(locals);
        foreach (var local in document.RootElement.EnumerateArray())
        {
            var name = local.GetProperty("name").GetString()!;
            var declared = local.GetProperty("type").GetString() ?? "";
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
        return parameters;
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

    // ---- compile and run ----

    private const string ThisName = "__this";
    private const string Entry = "CodingPadExpression";

    private object? Run(Script current, string text, List<Parameter> parameters, List<string> enclosing, out bool isVoid)
    {
        var expression = SyntaxFactory.ParseExpression(text.Trim().TrimEnd(';'), options: current.ParseOptions, consumeFullText: true);
        if (expression.GetDiagnostics().FirstOrDefault(d => d.Severity == DiagnosticSeverity.Error) is { } invalid)
            throw new Unavailable($"{invalid.Id}: {invalid.GetMessage()}");
        Reject(expression, parameters);
        var self = parameters.FirstOrDefault(p => p.Name == "this");
        expression = (ExpressionSyntax)new ThisRewriter().Visit(expression);
        if (self is not null) self.Name = ThisName;

        isVoid = false;
        var scoped = false;
        string? first = null;
        // Each pass repairs one kind of failure: a void expression, a member of
        // `this` or of the paused class written bare, or a local whose type has
        // no C# spelling. Only compiling is repeated: the expression runs once.
        for (var attempt = 0; ; attempt++)
        {
            var (compilation, method) = Compile(current, expression, parameters, scoped ? enclosing : [], isVoid);
            using var image = new MemoryStream();
            var result = compilation.Emit(image);
            if (result.Success)
            {
                image.Position = 0;
                var context = new EvaluationContext(current);
                Loaded.Add(context);
                var assembly = context.LoadFromStream(image);
                var run = assembly.GetType(Entry)!.GetMethod("Run")!;
                return run.Invoke(null, [parameters.Select(p => p.Value).ToArray()]);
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
                var declarations = method.Body!.Statements.OfType<LocalDeclarationStatementSyntax>().ToArray();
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
    // script's internal or private types need no accessible signature.
    private static (CSharpCompilation, MethodDeclarationSyntax) Compile(
        Script current, ExpressionSyntax expression, List<Parameter> parameters, List<string> statics, bool isVoid)
    {
        var body = new StringBuilder("public static object Run(object[] __values) {\n");
        for (var index = 0; index < parameters.Count; index++)
        {
            var (declared, local) = (parameters[index].Type, Escape(parameters[index].Name));
            body.Append($"{declared} {local} = ({declared})__values[{index}];\n");
        }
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

    // Locals are passed by value, so writing one would look like it worked and
    // change nothing in the paused script.
    private static void Reject(ExpressionSyntax expression, List<Parameter> parameters)
    {
        foreach (var node in expression.DescendantNodesAndSelf())
        {
            if (node is AwaitExpressionSyntax)
                throw new Unavailable("await can't be used while paused: other threads are stopped.");
            var target = node switch
            {
                AssignmentExpressionSyntax assignment => assignment.Left,
                PrefixUnaryExpressionSyntax prefix when prefix.Kind() is SyntaxKind.PreIncrementExpression or SyntaxKind.PreDecrementExpression => prefix.Operand,
                PostfixUnaryExpressionSyntax postfix when postfix.Kind() is SyntaxKind.PostIncrementExpression or SyntaxKind.PostDecrementExpression => postfix.Operand,
                _ => null
            };
            if (node is ArgumentSyntax argument && !argument.RefKindKeyword.IsKind(SyntaxKind.None) &&
                !argument.RefKindKeyword.IsKind(SyntaxKind.InKeyword))
                target = argument.Expression;
            if (target is IdentifierNameSyntax name && parameters.Any(p => p.Name == name.Identifier.ValueText))
                throw new Unavailable($"Changing the local variable '{name.Identifier.ValueText}' isn't supported while paused.");
        }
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

    private static int Hold(IDebugCarrier carrier, object? value) => ((DebugEval)carrier).Hold(value);
}
