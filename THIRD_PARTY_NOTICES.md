# Third-party notices

## dncdbg 1.4.1

[Upstream license](https://raw.githubusercontent.com/viewizard/dncdbg/v1.4.1/LICENSE)

```text
MIT License

Copyright (c) 2017-2025 Samsung Electronics Co., Ltd.
Copyright (c) 2026 Mikhail Kurinnoi

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## dbgshim

Bundled as `libdbgshim.so`, `dbgshim.dll`, or `libdbgshim.dylib`.

[Upstream license](https://raw.githubusercontent.com/dotnet/diagnostics/main/LICENSE.TXT)

```text
The MIT License (MIT)

Copyright (c) .NET Foundation and Contributors

All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## debugpy 1.8.23

Bundled in `tools/debugpy`, without the wheel's debug symbols (`.pdb`) and generated C files.

[Upstream license](https://raw.githubusercontent.com/microsoft/debugpy/v1.8.23/LICENSE)

```text
    debugpy

    Copyright (c) Microsoft Corporation
    All rights reserved.

    MIT License

    Permission is hereby granted, free of charge, to any person obtaining a copy of
    this software and associated documentation files (the "Software"), to deal in
    the Software without restriction, including without limitation the rights to
    use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
    the Software, and to permit persons to whom the Software is furnished to do so,
    subject to the following conditions:

    The above copyright notice and this permission notice shall be included in all
    copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED *AS IS*, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
    FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
    COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
    IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
    CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

### PyDev.Debugger

debugpy includes PyDev.Debugger (pydevd), copyright Brainwy Software Ltda., in
`tools/debugpy/debugpy/_vendored/pydevd`. It is licensed under the
[Eclipse Public License 1.0](https://www.eclipse.org/legal/epl-v10.html), not MIT.
CodingPad does not change its source code, which ships in that folder and is also
available from [debugpy](https://github.com/microsoft/debugpy/tree/v1.8.23/src/debugpy/_vendored/pydevd)
and [PyDev.Debugger](https://github.com/fabioz/PyDev.Debugger).

PyDev.Debugger in turn includes material from:

| Project | License |
| --- | --- |
| Python (CPython) and Python xreload | Python Software Foundation License |
| Yuli Fitterman; Brainwy Software Ltda.; Microsoft Corporation | Apache-2.0 |
| Spyder (Pierre Raybaut) | MIT |
| IPython | BSD-3-Clause |
| six | MIT |
| WinAppDbg (Mario Vilas) | BSD-3-Clause |
| XML-RPC client interface for Python (Secret Labs AB, Fredrik Lundh) | HPND |
| bytecode | MIT |
| scandir | BSD-3-Clause |

The notices for these projects and the license texts, including the EPL, are in
`tools/debugpy/debugpy/ThirdPartyNotices.txt` in the installed app and in
[debugpy's repository](https://github.com/microsoft/debugpy/blob/v1.8.23/src/debugpy/ThirdPartyNotices.txt).
For Apache-2.0, that file has only the notices. The full license text is at
[apache.org](https://www.apache.org/licenses/LICENSE-2.0) and in
[CodingPad's repository](https://github.com/joeizang/codingpad/blob/master/LICENSE-APACHE).
