param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'

# The integration test supplies a fresh directory. Everything created here is synthetic.
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName WindowsBase
$docx = Join-Path $Directory 'sample.docx'
$stream = [IO.File]::Open($docx, 'CreateNew', 'ReadWrite', 'None')
try {
    $zip = [IO.Compression.ZipArchive]::new($stream, 'Create', $true)
    try {
        $parts = @{
            '[Content_Types].xml' = @'
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
</Types>
'@
            '_rels/.rels' = @'
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
</Relationships>
'@
            'word/document.xml' = @'
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t>Bunny</w:t></w:r></w:p></w:body>
</w:document>
'@
            'docProps/core.xml' = @'
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
    xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"
    xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:creator>Bunny &amp; Claude</dc:creator>
  <dc:title>Titre &amp; contrat</dc:title>
  <dc:description>Document &amp; essai</dc:description>
  <cp:lastModifiedBy>Different editor</cp:lastModifiedBy>
  <dcterms:created xsi:type="dcterms:W3CDTF">2018-01-02T03:04:05Z</dcterms:created>
  <dcterms:modified xsi:type="dcterms:W3CDTF">2022-05-06T07:08:09Z</dcterms:modified>
</cp:coreProperties>
'@
        }
        foreach ($name in $parts.Keys) {
            $entry = $zip.CreateEntry($name, [IO.Compression.CompressionLevel]::Optimal)
            $writer = [IO.StreamWriter]::new($entry.Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.Write($parts[$name]) } finally { $writer.Dispose() }
        }
    } finally { $zip.Dispose() }
} finally { $stream.Dispose() }

# Check the document with the independent WindowsBase OPC reader.
$package = [IO.Packaging.Package]::Open($docx, 'Open', 'Read')
try {
    $props = $package.PackageProperties
    if ($props.Creator -cne 'Bunny & Claude' -or
        $props.Title -cne 'Titre & contrat' -or
        $props.Description -cne 'Document & essai' -or
        $props.Modified.ToUniversalTime().ToString('s') -cne '2022-05-06T07:08:09') {
        throw 'Invalid synthetic Office document properties'
    }
} finally { $package.Close() }
[IO.File]::SetLastWriteTimeUtc($docx, [datetime]::new(2025, 1, 1, 0, 0, 0, [DateTimeKind]::Utc))

function Write-CoreVariant([string]$Name, [string]$Xml) {
    $variant = Join-Path $Directory $Name
    [IO.File]::Copy($docx, $variant)
    $stream = [IO.File]::Open($variant, 'Open', 'ReadWrite', 'None')
    try {
        $zip = [IO.Compression.ZipArchive]::new($stream, 'Update', $true)
        try {
            $zip.GetEntry('docProps/core.xml').Delete()
            $entry = $zip.CreateEntry('docProps/core.xml', [IO.Compression.CompressionLevel]::Optimal)
            $writer = [IO.StreamWriter]::new($entry.Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.Write($Xml) } finally { $writer.Dispose() }
        } finally { $zip.Dispose() }
    } finally { $stream.Dispose() }
}
$core = $parts['docProps/core.xml']
Write-CoreVariant 'untitled.docx' $core.Replace('<dc:title>Titre &amp; contrat</dc:title>', '')
# A small archive with valid metadata XML above the decompressed byte limit.
Write-CoreVariant 'oversized.docx' $core.Replace('Document &amp; essai', ('A' * 131072))

$source = Join-Path $Directory 'sample.cs'
$exe = Join-Path $Directory 'sample.exe'
@'
using System.Reflection;
[assembly: AssemblyVersion("1.0.0.0")]
[assembly: AssemblyFileVersion("7.8.9.10")]
[assembly: AssemblyTitle("Bunny synthetic PE")]
class Proof { static void Main() {} }
'@ | Set-Content -Encoding Ascii -LiteralPath $source
$compiler = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
& $compiler /noconfig /nologo /target:exe "/out:$exe" $source
if ($LASTEXITCODE -ne 0) { throw 'Unable to build synthetic PE with the .NET Framework compiler' }
$version = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
if ($version.FileVersion -cne '7.8.9.10' -or $version.FileDescription -cne 'Bunny synthetic PE') {
    throw 'Invalid synthetic PE version resource'
}
