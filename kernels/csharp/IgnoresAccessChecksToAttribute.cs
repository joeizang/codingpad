namespace System.Runtime.CompilerServices;

// CoreCLR recognizes this attribute by name on debugger-generated assemblies.
[AttributeUsage(AttributeTargets.Assembly, AllowMultiple = true)]
internal sealed class IgnoresAccessChecksToAttribute(string assemblyName) : Attribute
{
    public string AssemblyName { get; } = assemblyName;
}
