// NexBot Windows OS-authenticated Named Pipe IPC bridge & DPAPI CurrentUser helper.
// Compiled at build time by pinned .NET Framework 4.x csc.exe (strict C# 5 syntax, never compiled on user machines).
//
// Modes:
//   --serve   --pipe \\.\pipe\nexbot-...    Named Pipe server with current-user SID DACL + PIPE_REJECT_REMOTE_CLIENTS.
//                                           Verifies each client via GetNamedPipeClientProcessId + OpenProcessToken(TokenUser)
//                                           + QueryFullProcessImageNameW + WinVerifyTrust Authenticode.
//   --connect --pipe \\.\pipe\nexbot-...    Named Pipe client with SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION.
//                                           Verifies server via GetNamedPipeServerProcessId + OpenProcessToken(TokenUser)
//                                           + QueryFullProcessImageNameW + WinVerifyTrust Authenticode BEFORE forwarding any byte.
//   --dpapi-protect                         Reads UTF-8 base64 plaintext from stdin, writes base64 DPAPI CurrentUser ciphertext.
//   --dpapi-unprotect                       Reads UTF-8 base64 DPAPI CurrentUser ciphertext from stdin, writes base64 plaintext.
//   --current-user-sid                      Prints current Windows user SID string and exits 0.

using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Security.Principal;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using Microsoft.Win32.SafeHandles;

namespace NexBot.WinIpc
{
    internal static class NativeMethods
    {
        public const uint PIPE_ACCESS_DUPLEX = 0x00000003;
        public const uint FILE_FLAG_OVERLAPPED = 0x40000000;
        public const uint PIPE_TYPE_BYTE = 0x00000000;
        public const uint PIPE_READMODE_BYTE = 0x00000000;
        public const uint PIPE_WAIT = 0x00000000;
        public const uint PIPE_REJECT_REMOTE_CLIENTS = 0x00000008;
        public const uint PIPE_UNLIMITED_INSTANCES = 255;

        public const uint GENERIC_READ = 0x80000000;
        public const uint GENERIC_WRITE = 0x40000000;
        public const uint OPEN_EXISTING = 3;
        public const uint SECURITY_SQOS_PRESENT = 0x00100000;
        public const uint SECURITY_IDENTIFICATION = 0x00010000;

        public const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
        public const uint TOKEN_QUERY = 0x0008;
        public const int TokenUser = 1;

        public const int ERROR_PIPE_CONNECTED = 535;
        public const int ERROR_PIPE_BUSY = 231;
        public const int ERROR_IO_PENDING = 997;
        public const int ProcessBasicInformation = 0;

        [StructLayout(LayoutKind.Sequential)]
        public struct OVERLAPPED
        {
            public IntPtr Internal;
            public IntPtr InternalHigh;
            public uint Offset;
            public uint OffsetHigh;
            public IntPtr hEvent;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct PROCESS_BASIC_INFORMATION
        {
            public IntPtr Reserved1;
            public IntPtr PebBaseAddress;
            public IntPtr Reserved2_0;
            public IntPtr Reserved2_1;
            public IntPtr UniqueProcessId;
            public IntPtr InheritedFromUniqueProcessId;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct FILETIME
        {
            public uint dwLowDateTime;
            public uint dwHighDateTime;
        }

        public static readonly Guid WINTRUST_ACTION_GENERIC_VERIFY_V2 = new Guid("00AAC56B-CD44-11d0-8CC2-00C04FC295EE");
        public const uint WTD_UI_NONE = 2;
        public const uint WTD_REVOKE_NONE = 0;
        public const uint WTD_CHOICE_FILE = 1;
        public const uint WTD_STATEACTION_VERIFY = 1;
        public const uint WTD_STATEACTION_CLOSE = 2;
        public const uint WTD_CACHE_ONLY_URL_RETRIEVAL = 0x00001000;

        [StructLayout(LayoutKind.Sequential)]
        public struct SECURITY_ATTRIBUTES
        {
            public int nLength;
            public IntPtr lpSecurityDescriptor;
            [MarshalAs(UnmanagedType.Bool)]
            public bool bInheritHandle;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct SID_AND_ATTRIBUTES
        {
            public IntPtr Sid;
            public uint Attributes;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct TOKEN_USER
        {
            public SID_AND_ATTRIBUTES User;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        public struct WINTRUST_FILE_INFO
        {
            public uint cbStruct;
            public string pcwszFilePath;
            public IntPtr hFile;
            public IntPtr pgKnownSubject;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        public struct WINTRUST_DATA
        {
            public uint cbStruct;
            public IntPtr pPolicyCallbackData;
            public IntPtr pSIPClientData;
            public uint dwUIChoice;
            public uint fdwRevocationChecks;
            public uint dwUnionChoice;
            public IntPtr pFile;
            public uint dwStateAction;
            public IntPtr hWVTStateData;
            public string pwszURLReference;
            public uint dwProvFlags;
            public uint dwUIContext;
        }

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        public static extern SafeFileHandle CreateNamedPipeW(
            string lpName,
            uint dwOpenMode,
            uint dwPipeMode,
            uint nMaxInstances,
            uint nOutBufferSize,
            uint nInBufferSize,
            uint nDefaultTimeOut,
            ref SECURITY_ATTRIBUTES lpSecurityAttributes);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool ConnectNamedPipe(SafeFileHandle hNamedPipe, IntPtr lpOverlapped);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool DisconnectNamedPipe(SafeFileHandle hNamedPipe);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool ReadFile(
            SafeFileHandle hFile,
            IntPtr lpBuffer,
            uint nNumberOfBytesToRead,
            out uint lpNumberOfBytesRead,
            IntPtr lpOverlapped);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool WriteFile(
            SafeFileHandle hFile,
            IntPtr lpBuffer,
            uint nNumberOfBytesToWrite,
            out uint lpNumberOfBytesWritten,
            IntPtr lpOverlapped);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetOverlappedResult(
            SafeFileHandle hFile,
            IntPtr lpOverlapped,
            out uint lpNumberOfBytesTransferred,
            [MarshalAs(UnmanagedType.Bool)] bool bWait);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool CancelIoEx(SafeFileHandle hFile, IntPtr lpOverlapped);

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        public static extern SafeFileHandle CreateFileW(
            string lpFileName,
            uint dwDesiredAccess,
            uint dwShareMode,
            IntPtr lpSecurityAttributes,
            uint dwCreationDisposition,
            uint dwFlagsAndAttributes,
            IntPtr hTemplateFile);

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool WaitNamedPipeW(string lpNamedPipeName, uint nTimeOut);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetNamedPipeClientProcessId(SafeFileHandle Pipe, out uint ClientProcessId);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetNamedPipeServerProcessId(SafeFileHandle Pipe, out uint ServerProcessId);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern IntPtr OpenProcess(uint dwDesiredAccess, [MarshalAs(UnmanagedType.Bool)] bool bInheritHandle, uint dwProcessId);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool CloseHandle(IntPtr hObject);

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool QueryFullProcessImageNameW(IntPtr hProcess, uint dwFlags, StringBuilder lpExeName, ref uint lpdwSize);

        [DllImport("advapi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool OpenProcessToken(IntPtr ProcessHandle, uint DesiredAccess, out IntPtr TokenHandle);

        [DllImport("advapi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetTokenInformation(IntPtr TokenHandle, int TokenInformationClass, IntPtr TokenInformation, uint TokenInformationLength, out uint ReturnLength);

        [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool ConvertSidToStringSidW(IntPtr pSid, out IntPtr strSid);

        [DllImport("kernel32.dll")]
        public static extern IntPtr LocalFree(IntPtr hMem);

        [DllImport("wintrust.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        public static extern int WinVerifyTrust(IntPtr hwnd, [MarshalAs(UnmanagedType.LPStruct)] Guid pgActionID, ref WINTRUST_DATA pWVTData);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern IntPtr GetCurrentProcess();

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetProcessTimes(
            IntPtr hProcess,
            out FILETIME lpCreationTime,
            out FILETIME lpExitTime,
            out FILETIME lpKernelTime,
            out FILETIME lpUserTime);

        [DllImport("ntdll.dll")]
        public static extern int NtQueryInformationProcess(
            IntPtr processHandle,
            int processInformationClass,
            ref PROCESS_BASIC_INFORMATION processInformation,
            int processInformationLength,
            out int returnLength);
    }

    internal static class PeerInspector
    {
        public static string GetCurrentUserSid()
        {
            using (WindowsIdentity id = WindowsIdentity.GetCurrent())
            {
                return id != null && id.User != null ? id.User.Value : "";
            }
        }

        private static string GetOwnExecutablePath()
        {
            return ReadProcessImagePath(NativeMethods.GetCurrentProcess());
        }

        private static ulong ReadProcessCreationFileTime(IntPtr hProc)
        {
            NativeMethods.FILETIME created, exited, kernel, user;
            if (!NativeMethods.GetProcessTimes(hProc, out created, out exited, out kernel, out user))
            {
                return 0;
            }
            return (((ulong)created.dwHighDateTime) << 32) | created.dwLowDateTime;
        }

        private static uint ReadParentPid(IntPtr hProc)
        {
            NativeMethods.PROCESS_BASIC_INFORMATION pbi = new NativeMethods.PROCESS_BASIC_INFORMATION();
            int returned = 0;
            int status = NativeMethods.NtQueryInformationProcess(
                hProc,
                NativeMethods.ProcessBasicInformation,
                ref pbi,
                Marshal.SizeOf(typeof(NativeMethods.PROCESS_BASIC_INFORMATION)),
                out returned);
            if (status != 0) return 0;
            long raw = pbi.InheritedFromUniqueProcessId.ToInt64();
            if (raw <= 1 || raw > uint.MaxValue) return 0;
            return (uint)raw;
        }

        /**
         * Inspects a Named Pipe peer process. When the direct pipe endpoint is this same
         * `nexbot-win-ipc.exe` bridge binary, resolves and verifies its live parent process
         * (`parentCreationTime <= bridgeCreationTime`, matching user SID, and Authenticode on
         * BOTH bridge and parent) so an untrusted caller cannot hide behind the bridge helper.
         */
        public static Dictionary<string, object> InspectEndpointOwner(uint pipePid)
        {
            Dictionary<string, object> direct = InspectProcess(pipePid);
            string ownExe = GetOwnExecutablePath();
            string directExe = direct["executablePath"] as string;
            if (string.IsNullOrEmpty(ownExe) || string.IsNullOrEmpty(directExe) ||
                !string.Equals(Path.GetFullPath(ownExe), Path.GetFullPath(directExe), StringComparison.OrdinalIgnoreCase))
            {
                return direct;
            }

            Dictionary<string, object> failClosed = new Dictionary<string, object>();
            failClosed["pid"] = 0;
            failClosed["sid"] = "";
            failClosed["executablePath"] = null;
            failClosed["authenticodeVerified"] = false;
            failClosed["signerThumbprint"] = null;
            failClosed["bridgePid"] = (int)pipePid;

            IntPtr hBridge = NativeMethods.OpenProcess(NativeMethods.PROCESS_QUERY_LIMITED_INFORMATION, false, pipePid);
            if (hBridge == IntPtr.Zero) return failClosed;

            uint parentPid = 0;
            ulong bridgeCreateTime = 0;
            try
            {
                bridgeCreateTime = ReadProcessCreationFileTime(hBridge);
                parentPid = ReadParentPid(hBridge);
            }
            finally
            {
                NativeMethods.CloseHandle(hBridge);
            }
            if (parentPid <= 1 || bridgeCreateTime == 0) return failClosed;

            IntPtr hParent = NativeMethods.OpenProcess(NativeMethods.PROCESS_QUERY_LIMITED_INFORMATION, false, parentPid);
            if (hParent == IntPtr.Zero) return failClosed;

            ulong parentCreateTime = 0;
            try
            {
                parentCreateTime = ReadProcessCreationFileTime(hParent);
            }
            finally
            {
                NativeMethods.CloseHandle(hParent);
            }
            // Reject recycled parent PIDs (parent must have been created at or before the bridge child).
            if (parentCreateTime == 0 || parentCreateTime > bridgeCreateTime) return failClosed;

            Dictionary<string, object> parentInfo = InspectProcess(parentPid);
            string bridgeSid = Convert.ToString(direct["sid"]);
            string parentSid = Convert.ToString(parentInfo["sid"]);
            if (string.IsNullOrEmpty(bridgeSid) || !string.Equals(bridgeSid, parentSid, StringComparison.OrdinalIgnoreCase))
            {
                return failClosed;
            }

            bool bridgeSigned = direct.ContainsKey("authenticodeVerified") && (direct["authenticodeVerified"] is bool) && (bool)direct["authenticodeVerified"];
            bool parentSigned = parentInfo.ContainsKey("authenticodeVerified") && (parentInfo["authenticodeVerified"] is bool) && (bool)parentInfo["authenticodeVerified"];
            parentInfo["authenticodeVerified"] = bridgeSigned && parentSigned;
            parentInfo["bridgePid"] = (int)pipePid;
            parentInfo["bridgeExecutablePath"] = directExe;
            return parentInfo;
        }

        public static Dictionary<string, object> InspectProcess(uint pid)
        {
            Dictionary<string, object> info = new Dictionary<string, object>();
            info["pid"] = (int)pid;
            info["sid"] = "";
            info["executablePath"] = null;
            info["authenticodeVerified"] = false;
            info["signerThumbprint"] = null;

            if (pid <= 1)
            {
                return info;
            }

            IntPtr hProc = NativeMethods.OpenProcess(NativeMethods.PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
            if (hProc == IntPtr.Zero)
            {
                return info;
            }
            try
            {
                info["sid"] = ReadProcessUserSid(hProc);
                string exePath = ReadProcessImagePath(hProc);
                info["executablePath"] = exePath;
                if (!string.IsNullOrEmpty(exePath))
                {
                    string thumbprint;
                    bool verified = VerifyAuthenticode(exePath, out thumbprint);
                    info["authenticodeVerified"] = verified;
                    info["signerThumbprint"] = thumbprint;
                }
            }
            finally
            {
                NativeMethods.CloseHandle(hProc);
            }
            return info;
        }

        private static string ReadProcessUserSid(IntPtr hProc)
        {
            IntPtr hToken = IntPtr.Zero;
            if (!NativeMethods.OpenProcessToken(hProc, NativeMethods.TOKEN_QUERY, out hToken) || hToken == IntPtr.Zero)
            {
                return "";
            }
            IntPtr buf = IntPtr.Zero;
            IntPtr sidStrPtr = IntPtr.Zero;
            try
            {
                uint needed = 0;
                NativeMethods.GetTokenInformation(hToken, NativeMethods.TokenUser, IntPtr.Zero, 0, out needed);
                if (needed == 0 || needed > 65536)
                {
                    return "";
                }
                buf = Marshal.AllocHGlobal((int)needed);
                if (!NativeMethods.GetTokenInformation(hToken, NativeMethods.TokenUser, buf, needed, out needed))
                {
                    return "";
                }
                NativeMethods.TOKEN_USER tokenUser = (NativeMethods.TOKEN_USER)Marshal.PtrToStructure(buf, typeof(NativeMethods.TOKEN_USER));
                if (tokenUser.User.Sid == IntPtr.Zero)
                {
                    return "";
                }
                if (!NativeMethods.ConvertSidToStringSidW(tokenUser.User.Sid, out sidStrPtr) || sidStrPtr == IntPtr.Zero)
                {
                    return "";
                }
                return Marshal.PtrToStringUni(sidStrPtr) ?? "";
            }
            finally
            {
                if (sidStrPtr != IntPtr.Zero) NativeMethods.LocalFree(sidStrPtr);
                if (buf != IntPtr.Zero) Marshal.FreeHGlobal(buf);
                NativeMethods.CloseHandle(hToken);
            }
        }

        private static string ReadProcessImagePath(IntPtr hProc)
        {
            StringBuilder sb = new StringBuilder(4096);
            uint size = (uint)sb.Capacity;
            if (NativeMethods.QueryFullProcessImageNameW(hProc, 0, sb, ref size) && size > 0)
            {
                return sb.ToString();
            }
            return null;
        }

        public static bool VerifyAuthenticode(string filePath, out string thumbprint)
        {
            thumbprint = null;
            IntPtr pFileInfo = IntPtr.Zero;
            try
            {
                NativeMethods.WINTRUST_FILE_INFO fileInfo = new NativeMethods.WINTRUST_FILE_INFO();
                fileInfo.cbStruct = (uint)Marshal.SizeOf(typeof(NativeMethods.WINTRUST_FILE_INFO));
                fileInfo.pcwszFilePath = filePath;
                fileInfo.hFile = IntPtr.Zero;
                fileInfo.pgKnownSubject = IntPtr.Zero;

                pFileInfo = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(NativeMethods.WINTRUST_FILE_INFO)));
                Marshal.StructureToPtr(fileInfo, pFileInfo, false);

                NativeMethods.WINTRUST_DATA data = new NativeMethods.WINTRUST_DATA();
                data.cbStruct = (uint)Marshal.SizeOf(typeof(NativeMethods.WINTRUST_DATA));
                data.dwUIChoice = NativeMethods.WTD_UI_NONE;
                data.fdwRevocationChecks = NativeMethods.WTD_REVOKE_NONE;
                data.dwUnionChoice = NativeMethods.WTD_CHOICE_FILE;
                data.pFile = pFileInfo;
                data.dwStateAction = NativeMethods.WTD_STATEACTION_VERIFY;
                data.dwProvFlags = NativeMethods.WTD_CACHE_ONLY_URL_RETRIEVAL;

                int status = NativeMethods.WinVerifyTrust(IntPtr.Zero, NativeMethods.WINTRUST_ACTION_GENERIC_VERIFY_V2, ref data);
                data.dwStateAction = NativeMethods.WTD_STATEACTION_CLOSE;
                NativeMethods.WinVerifyTrust(IntPtr.Zero, NativeMethods.WINTRUST_ACTION_GENERIC_VERIFY_V2, ref data);

                if (status == 0)
                {
                    try
                    {
                        X509Certificate cert = X509Certificate.CreateFromSignedFile(filePath);
                        if (cert != null)
                        {
                            X509Certificate2 cert2 = new X509Certificate2(cert);
                            thumbprint = cert2.Thumbprint;
                        }
                    }
                    catch { }
                    return true;
                }
                return false;
            }
            catch
            {
                return false;
            }
            finally
            {
                if (pFileInfo != IntPtr.Zero) Marshal.FreeHGlobal(pFileInfo);
            }
        }
    }

    internal sealed class PipeConnection
    {
        private static readonly UTF8Encoding Utf8NoBom = new UTF8Encoding(false);
        public readonly int Id;
        public readonly SafeFileHandle Handle;
        public readonly object WriteLock = new object();
        public volatile bool Closed;

        private readonly byte[] _readChunk = new byte[65536];
        private readonly MemoryStream _lineBuf = new MemoryStream();
        private readonly Queue<string> _pendingLines = new Queue<string>();

        public PipeConnection(int id, SafeFileHandle handle)
        {
            Id = id;
            Handle = handle;
        }

        public string ReadLine()
        {
            if (_pendingLines.Count > 0) return _pendingLines.Dequeue();

            int ovSize = Marshal.SizeOf(typeof(NativeMethods.OVERLAPPED));
            IntPtr pOv = Marshal.AllocHGlobal(ovSize);
            GCHandle pin = GCHandle.Alloc(_readChunk, GCHandleType.Pinned);
            using (ManualResetEvent evt = new ManualResetEvent(false))
            {
                try
                {
                    while (!Closed)
                    {
                        evt.Reset();
                        NativeMethods.OVERLAPPED ov = new NativeMethods.OVERLAPPED();
                        ov.hEvent = evt.SafeWaitHandle.DangerousGetHandle();
                        Marshal.StructureToPtr(ov, pOv, false);

                        uint bytesRead = 0;
                        bool ok = NativeMethods.ReadFile(Handle, pin.AddrOfPinnedObject(), (uint)_readChunk.Length, out bytesRead, pOv);
                        if (!ok)
                        {
                            int err = Marshal.GetLastWin32Error();
                            if (err == NativeMethods.ERROR_IO_PENDING)
                            {
                                if (!NativeMethods.GetOverlappedResult(Handle, pOv, out bytesRead, true))
                                {
                                    return null;
                                }
                            }
                            else
                            {
                                return null;
                            }
                        }
                        if (bytesRead == 0) return null;

                        int start = 0;
                        int count = (int)bytesRead;
                        for (int i = 0; i < count; i++)
                        {
                            if (_readChunk[i] == (byte)'\n')
                            {
                                if (i > start) _lineBuf.Write(_readChunk, start, i - start);
                                byte[] raw = _lineBuf.ToArray();
                                _lineBuf.SetLength(0);
                                int len = raw.Length;
                                if (len > 0 && raw[len - 1] == (byte)'\r') len--;
                                _pendingLines.Enqueue(Utf8NoBom.GetString(raw, 0, len));
                                start = i + 1;
                            }
                        }
                        if (start < count) _lineBuf.Write(_readChunk, start, count - start);
                        if (_pendingLines.Count > 0) return _pendingLines.Dequeue();
                    }
                    return null;
                }
                finally
                {
                    if (pin.IsAllocated) pin.Free();
                    Marshal.FreeHGlobal(pOv);
                }
            }
        }

        public void SendLine(string line)
        {
            byte[] payload = Utf8NoBom.GetBytes((line ?? "") + "\n");
            lock (WriteLock)
            {
                if (Closed) return;
                int ovSize = Marshal.SizeOf(typeof(NativeMethods.OVERLAPPED));
                IntPtr pOv = Marshal.AllocHGlobal(ovSize);
                GCHandle pin = GCHandle.Alloc(payload, GCHandleType.Pinned);
                using (ManualResetEvent evt = new ManualResetEvent(false))
                {
                    try
                    {
                        int offset = 0;
                        while (!Closed && offset < payload.Length)
                        {
                            evt.Reset();
                            NativeMethods.OVERLAPPED ov = new NativeMethods.OVERLAPPED();
                            ov.hEvent = evt.SafeWaitHandle.DangerousGetHandle();
                            Marshal.StructureToPtr(ov, pOv, false);

                            uint written = 0;
                            IntPtr ptr = new IntPtr(pin.AddrOfPinnedObject().ToInt64() + offset);
                            bool ok = NativeMethods.WriteFile(Handle, ptr, (uint)(payload.Length - offset), out written, pOv);
                            if (!ok)
                            {
                                int err = Marshal.GetLastWin32Error();
                                if (err == NativeMethods.ERROR_IO_PENDING)
                                {
                                    if (!NativeMethods.GetOverlappedResult(Handle, pOv, out written, true))
                                    {
                                        Close();
                                        return;
                                    }
                                }
                                else
                                {
                                    Close();
                                    return;
                                }
                            }
                            if (written == 0)
                            {
                                Close();
                                return;
                            }
                            offset += (int)written;
                        }
                    }
                    catch
                    {
                        Close();
                    }
                    finally
                    {
                        if (pin.IsAllocated) pin.Free();
                        Marshal.FreeHGlobal(pOv);
                    }
                }
            }
        }

        public void Close()
        {
            if (Closed) return;
            Closed = true;
            try { NativeMethods.CancelIoEx(Handle, IntPtr.Zero); } catch { }
            try { NativeMethods.DisconnectNamedPipe(Handle); } catch { }
            try { Handle.Dispose(); } catch { }
        }
    }

    internal static class Program
    {
        private static readonly object StdoutLock = new object();
        private static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = 16 * 1024 * 1024 };

        private static int Main(string[] args)
        {
            if (args.Length == 0)
            {
                Console.Error.WriteLine("usage: nexbot-win-ipc [--serve|--connect] --pipe <name> | --dpapi-protect | --dpapi-unprotect | --current-user-sid");
                return 2;
            }

            string mode = args[0];
            if (mode == "--current-user-sid")
            {
                UTF8Encoding utf8 = new UTF8Encoding(false);
                using (StreamWriter w = new StreamWriter(Console.OpenStandardOutput(), utf8, 1024, true))
                {
                    w.WriteLine(PeerInspector.GetCurrentUserSid());
                    w.Flush();
                }
                return 0;
            }
            if (mode == "--dpapi-protect" || mode == "--dpapi-unprotect")
            {
                return RunDpapi(mode == "--dpapi-protect");
            }
            if (mode == "--verify-file")
            {
                if (args.Length < 2 || string.IsNullOrEmpty(args[1]))
                {
                    Console.Error.WriteLine("usage: --verify-file <path>");
                    return 2;
                }
                string thumbprint;
                bool ok = PeerInspector.VerifyAuthenticode(args[1], out thumbprint);
                Dictionary<string, object> res = new Dictionary<string, object>();
                res["signed"] = ok;
                res["thumbprint"] = thumbprint ?? "";
                UTF8Encoding utf8 = new UTF8Encoding(false);
                using (StreamWriter w = new StreamWriter(Console.OpenStandardOutput(), utf8, 4096, true))
                {
                    w.WriteLine(Json.Serialize(res));
                    w.Flush();
                }
                return ok ? 0 : 1;
            }

            string pipeName = null;
            for (int i = 1; i < args.Length - 1; i++)
            {
                if (args[i] == "--pipe")
                {
                    pipeName = args[i + 1];
                }
            }
            if (string.IsNullOrEmpty(pipeName) || !pipeName.StartsWith(@"\\.\pipe\", StringComparison.OrdinalIgnoreCase))
            {
                Console.Error.WriteLine("invalid --pipe argument");
                return 2;
            }

            if (mode == "--serve") return RunServer(pipeName);
            if (mode == "--connect") return RunClient(pipeName);
            Console.Error.WriteLine("unknown mode: " + mode);
            return 2;
        }

        private static int RunDpapi(bool protect)
        {
            try
            {
                UTF8Encoding utf8 = new UTF8Encoding(false);
                using (StreamReader reader = new StreamReader(Console.OpenStandardInput(), utf8, false, 4096, true))
                using (StreamWriter writer = new StreamWriter(Console.OpenStandardOutput(), utf8, 4096, true))
                {
                    string input = (reader.ReadToEnd() ?? "").Trim();
                    byte[] raw = Convert.FromBase64String(input);
                    byte[] output = protect
                        ? ProtectedData.Protect(raw, null, DataProtectionScope.CurrentUser)
                        : ProtectedData.Unprotect(raw, null, DataProtectionScope.CurrentUser);
                    writer.Write(Convert.ToBase64String(output));
                    writer.Flush();
                }
                return 0;
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine("dpapi error: " + ex.Message);
                return 1;
            }
        }

        private static void EmitStdout(StreamWriter writer, Dictionary<string, object> payload)
        {
            string line = Json.Serialize(payload);
            lock (StdoutLock)
            {
                try
                {
                    writer.WriteLine(line);
                    writer.Flush();
                }
                catch { }
            }
        }

        private static SafeFileHandle CreateSecuredPipeInstance(string pipeName)
        {
            SecurityIdentifier currentUser;
            using (WindowsIdentity id = WindowsIdentity.GetCurrent())
            {
                if (id == null || id.User == null) throw new InvalidOperationException("Current Windows user SID unavailable");
                currentUser = id.User;
            }

            // Explicit current-user-only DACL (denies cross-user and network access, R11).
            RawSecurityDescriptor rsd = new RawSecurityDescriptor(
                ControlFlags.DiscretionaryAclPresent | ControlFlags.DiscretionaryAclProtected,
                currentUser,
                currentUser,
                null,
                new RawAcl(2, 1));
            CommonAce allowOwner = new CommonAce(
                AceFlags.None,
                AceQualifier.AccessAllowed,
                unchecked((int)0x1F01FF), // FILE_ALL_ACCESS
                currentUser,
                false,
                null);
            rsd.DiscretionaryAcl.InsertAce(0, allowOwner);
            byte[] sdBytes = new byte[rsd.BinaryLength];
            rsd.GetBinaryForm(sdBytes, 0);

            IntPtr sdPtr = Marshal.AllocHGlobal(sdBytes.Length);
            try
            {
                Marshal.Copy(sdBytes, 0, sdPtr, sdBytes.Length);
                NativeMethods.SECURITY_ATTRIBUTES sa = new NativeMethods.SECURITY_ATTRIBUTES();
                sa.nLength = Marshal.SizeOf(typeof(NativeMethods.SECURITY_ATTRIBUTES));
                sa.lpSecurityDescriptor = sdPtr;
                sa.bInheritHandle = false;

                SafeFileHandle handle = NativeMethods.CreateNamedPipeW(
                    pipeName,
                    NativeMethods.PIPE_ACCESS_DUPLEX | NativeMethods.FILE_FLAG_OVERLAPPED,
                    NativeMethods.PIPE_TYPE_BYTE | NativeMethods.PIPE_READMODE_BYTE | NativeMethods.PIPE_WAIT | NativeMethods.PIPE_REJECT_REMOTE_CLIENTS,
                    NativeMethods.PIPE_UNLIMITED_INSTANCES,
                    65536,
                    65536,
                    0,
                    ref sa);
                return handle;
            }
            finally
            {
                Marshal.FreeHGlobal(sdPtr);
            }
        }

        private static bool ConnectPipeOverlapped(SafeFileHandle handle)
        {
            int ovSize = Marshal.SizeOf(typeof(NativeMethods.OVERLAPPED));
            IntPtr pOv = Marshal.AllocHGlobal(ovSize);
            using (ManualResetEvent evt = new ManualResetEvent(false))
            {
                try
                {
                    NativeMethods.OVERLAPPED ov = new NativeMethods.OVERLAPPED();
                    ov.hEvent = evt.SafeWaitHandle.DangerousGetHandle();
                    Marshal.StructureToPtr(ov, pOv, false);
                    bool ok = NativeMethods.ConnectNamedPipe(handle, pOv);
                    if (ok) return true;
                    int err = Marshal.GetLastWin32Error();
                    if (err == NativeMethods.ERROR_PIPE_CONNECTED) return true;
                    if (err != NativeMethods.ERROR_IO_PENDING) return false;
                    uint transferred;
                    return NativeMethods.GetOverlappedResult(handle, pOv, out transferred, true);
                }
                finally
                {
                    Marshal.FreeHGlobal(pOv);
                }
            }
        }

        private static int RunServer(string pipeName)
        {
            UTF8Encoding utf8 = new UTF8Encoding(false);
            StreamReader stdin = new StreamReader(Console.OpenStandardInput(), utf8, false, 4096, true);
            StreamWriter stdout = new StreamWriter(Console.OpenStandardOutput(), utf8, 4096, true) { AutoFlush = true };

            object connsLock = new object();
            Dictionary<int, PipeConnection> conns = new Dictionary<int, PipeConnection>();
            int nextConnId = 0;
            int shuttingDown = 0;

            SafeFileHandle firstPipe = CreateSecuredPipeInstance(pipeName);
            if (firstPipe.IsInvalid)
            {
                Dictionary<string, object> err = new Dictionary<string, object>();
                err["type"] = "error";
                err["error"] = "CreateNamedPipeW failed: " + Marshal.GetLastWin32Error();
                EmitStdout(stdout, err);
                return 1;
            }

            Dictionary<string, object> ready = new Dictionary<string, object>();
            ready["type"] = "ready";
            ready["sid"] = PeerInspector.GetCurrentUserSid();
            EmitStdout(stdout, ready);

            Thread stdinThread = new Thread(delegate()
            {
                try
                {
                    string line;
                    while ((line = stdin.ReadLine()) != null)
                    {
                        if (string.IsNullOrWhiteSpace(line)) continue;
                        try
                        {
                            Dictionary<string, object> msg = Json.Deserialize<Dictionary<string, object>>(line);
                            if (msg == null) continue;
                            string type = msg.ContainsKey("type") ? Convert.ToString(msg["type"]) : "";
                            int cid = msg.ContainsKey("connId") ? Convert.ToInt32(msg["connId"]) : -1;
                            PipeConnection target = null;
                            lock (connsLock)
                            {
                                conns.TryGetValue(cid, out target);
                            }
                            if (target == null) continue;
                            if (type == "send" && msg.ContainsKey("line"))
                            {
                                target.SendLine(Convert.ToString(msg["line"]));
                            }
                            else if (type == "close")
                            {
                                target.Close();
                            }
                        }
                        catch { }
                    }
                }
                catch { }
                finally
                {
                    Interlocked.Exchange(ref shuttingDown, 1);
                    lock (connsLock)
                    {
                        foreach (PipeConnection c in conns.Values) c.Close();
                        conns.Clear();
                    }
                    Environment.Exit(0);
                }
            });
            stdinThread.IsBackground = true;
            stdinThread.Start();

            SafeFileHandle pendingPipe = firstPipe;
            while (Thread.VolatileRead(ref shuttingDown) == 0)
            {
                SafeFileHandle handle = pendingPipe ?? CreateSecuredPipeInstance(pipeName);
                pendingPipe = null;
                if (handle.IsInvalid)
                {
                    Thread.Sleep(50);
                    continue;
                }
                if (!ConnectPipeOverlapped(handle))
                {
                    handle.Dispose();
                    continue;
                }

                uint clientPid = 0;
                if (!NativeMethods.GetNamedPipeClientProcessId(handle, out clientPid) || clientPid <= 1)
                {
                    NativeMethods.DisconnectNamedPipe(handle);
                    handle.Dispose();
                    continue;
                }

                Dictionary<string, object> peer = PeerInspector.InspectEndpointOwner(clientPid);
                int cid = Interlocked.Increment(ref nextConnId);
                PipeConnection conn = new PipeConnection(cid, handle);
                lock (connsLock)
                {
                    conns[cid] = conn;
                }

                Dictionary<string, object> connectEvt = new Dictionary<string, object>();
                connectEvt["type"] = "connect";
                connectEvt["connId"] = cid;
                connectEvt["peer"] = peer;
                EmitStdout(stdout, connectEvt);

                Thread clientThread = new Thread(delegate()
                {
                    try
                    {
                        string line;
                        while (!conn.Closed && (line = conn.ReadLine()) != null)
                        {
                            Dictionary<string, object> msgEvt = new Dictionary<string, object>();
                            msgEvt["type"] = "message";
                            msgEvt["connId"] = cid;
                            msgEvt["line"] = line;
                            EmitStdout(stdout, msgEvt);
                        }
                    }
                    catch { }
                    finally
                    {
                        conn.Close();
                        lock (connsLock) { conns.Remove(cid); }
                        Dictionary<string, object> discEvt = new Dictionary<string, object>();
                        discEvt["type"] = "disconnect";
                        discEvt["connId"] = cid;
                        EmitStdout(stdout, discEvt);
                    }
                });
                clientThread.IsBackground = true;
                clientThread.Start();
            }

            return 0;
        }

        private static int RunClient(string pipeName)
        {
            UTF8Encoding utf8 = new UTF8Encoding(false);
            StreamReader stdin = new StreamReader(Console.OpenStandardInput(), utf8, false, 4096, true);
            StreamWriter stdout = new StreamWriter(Console.OpenStandardOutput(), utf8, 4096, true) { AutoFlush = true };

            SafeFileHandle handle = null;
            for (int attempt = 0; attempt < 20; attempt++)
            {
                handle = NativeMethods.CreateFileW(
                    pipeName,
                    NativeMethods.GENERIC_READ | NativeMethods.GENERIC_WRITE,
                    0,
                    IntPtr.Zero,
                    NativeMethods.OPEN_EXISTING,
                    NativeMethods.FILE_FLAG_OVERLAPPED | NativeMethods.SECURITY_SQOS_PRESENT | NativeMethods.SECURITY_IDENTIFICATION,
                    IntPtr.Zero);
                if (!handle.IsInvalid) break;
                int err = Marshal.GetLastWin32Error();
                handle.Dispose();
                if (err == NativeMethods.ERROR_PIPE_BUSY)
                {
                    NativeMethods.WaitNamedPipeW(pipeName, 500);
                    continue;
                }
                break;
            }

            if (handle == null || handle.IsInvalid)
            {
                Dictionary<string, object> errObj = new Dictionary<string, object>();
                errObj["type"] = "error";
                errObj["error"] = "CreateFileW pipe connect failed: " + Marshal.GetLastWin32Error();
                EmitStdout(stdout, errObj);
                return 1;
            }

            uint serverPid = 0;
            if (!NativeMethods.GetNamedPipeServerProcessId(handle, out serverPid) || serverPid <= 1)
            {
                handle.Dispose();
                Dictionary<string, object> errObj = new Dictionary<string, object>();
                errObj["type"] = "error";
                errObj["error"] = "GetNamedPipeServerProcessId failed";
                EmitStdout(stdout, errObj);
                return 1;
            }

            Dictionary<string, object> serverPeer = PeerInspector.InspectEndpointOwner(serverPid);
            Dictionary<string, object> connectedEvt = new Dictionary<string, object>();
            connectedEvt["type"] = "connected";
            connectedEvt["peer"] = serverPeer;
            EmitStdout(stdout, connectedEvt);

            PipeConnection conn = new PipeConnection(0, handle);
            Thread readerThread = new Thread(delegate()
            {
                try
                {
                    string line;
                    while (!conn.Closed && (line = conn.ReadLine()) != null)
                    {
                        Dictionary<string, object> msgEvt = new Dictionary<string, object>();
                        msgEvt["type"] = "message";
                        msgEvt["line"] = line;
                        EmitStdout(stdout, msgEvt);
                    }
                }
                catch { }
                finally
                {
                    conn.Close();
                    Environment.Exit(0);
                }
            });
            readerThread.IsBackground = true;
            readerThread.Start();

            try
            {
                string line;
                while (!conn.Closed && (line = stdin.ReadLine()) != null)
                {
                    if (string.IsNullOrWhiteSpace(line)) continue;
                    try
                    {
                        Dictionary<string, object> msg = Json.Deserialize<Dictionary<string, object>>(line);
                        if (msg != null && msg.ContainsKey("type") && Convert.ToString(msg["type"]) == "send" && msg.ContainsKey("line"))
                        {
                            conn.SendLine(Convert.ToString(msg["line"]));
                        }
                    }
                    catch { }
                }
            }
            finally
            {
                conn.Close();
            }
            return 0;
        }
    }
}
