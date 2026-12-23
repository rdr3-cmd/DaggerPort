@echo off
rem Builds DaggerLauncher.exe with the C# compiler that ships with Windows (.NET Framework 4).
set F=%WINDIR%\Microsoft.NET\Framework64\v4.0.30319
"%F%\csc.exe" /nologo /target:winexe /optimize+ /win32icon:"%~dp0icon\dagger.ico" /resource:"%~dp0icon\hero.jpg",hero.jpg /out:"%~dp0..\DaggerLauncher.exe" /r:"%F%\WPF\PresentationFramework.dll" /r:"%F%\WPF\PresentationCore.dll" /r:"%F%\WPF\WindowsBase.dll" /r:"%F%\System.Xaml.dll" /r:"%F%\System.Xml.dll" /r:"%F%\System.IO.Compression.dll" /r:"%F%\System.IO.Compression.FileSystem.dll" "%~dp0DaggerLauncher.cs" "%~dp0HardwareProbe.cs" "%~dp0SessionReport.cs" "%~dp0LosslessScaling.cs"
