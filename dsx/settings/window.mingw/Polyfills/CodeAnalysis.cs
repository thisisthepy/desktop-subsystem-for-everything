namespace System.Diagnostics.CodeAnalysis;

// The two nullable attributes PolySharp's System.Index and System.Range use. They stay
// internal to this assembly, as such attributes are in every library, so they never meet a
// public type of the same name when the apps are merged.

[AttributeUsage(AttributeTargets.Parameter)]
internal sealed class NotNullWhenAttribute : Attribute
{
    public NotNullWhenAttribute(bool returnValue) => ReturnValue = returnValue;

    public bool ReturnValue { get; }
}

[AttributeUsage(AttributeTargets.Method, Inherited = false)]
internal sealed class DoesNotReturnAttribute : Attribute
{
}
