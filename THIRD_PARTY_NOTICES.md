# Third-party notices

hanabira code is MIT licensed (see `LICENSE`). The container image and the
server binary also include the third-party data below. Content sources used by
the upstream project are listed in the README ("Sources & Literature").

## JMdict and KANJIDIC2 (EDRDG)

`reference.db` in the image is built from:

- **JMdict** (English), via the jmdict-simplified Yomitan release
  `JMdict_english-2024-05-12.zip`
- **KANJIDIC2** `kanjidic2-2024-120.xml.gz`

Both are the property of the
[Electronic Dictionary Research and Development Group](https://www.edrdg.org/)
and are used in conformance with the Group's
[licence](https://www.edrdg.org/edrdg/licence.html), under the
[Creative Commons Attribution-ShareAlike 4.0](https://creativecommons.org/licenses/by-sa/4.0/)
licence. The derived dictionary data in `reference.db` is distributed under
the same licence. Pinned copies with SHA-256 sums:
<https://github.com/elanmoridin/stronghold-hanabira/releases/tag/dictdata-2024-05>
(fetched by `scripts/fetch-dictdata.sh`). Project pages:
[JMdict](https://www.edrdg.org/jmdict/j_jmdict.html),
[KANJIDIC](https://www.edrdg.org/wiki/index.php/KANJIDIC_Project),
[KRADFILE](https://www.edrdg.org/krad/kradinf.html).

## Audio

No audio ships in the image. If you mount Jitendex audio clips
(`/data/audio/jitendex_audio`), they come from
[Jitendex](https://jitendex.org) (CC BY-SA 4.0); keep its attribution.

## Morphological analysis: Lindera (MIT) with embedded dictionaries

The server embeds [Lindera](https://github.com/lindera/lindera) 7.2.0 (MIT)
and two dictionaries. Their notices are reproduced verbatim below.

### lindera-ipadic (mecab-ipadic-2.7.0-20070801)

```text
===========================================================================
Lindera Morphological Analyzer
===========================================================================

This software includes a binary and/or source version of data from

  mecab-ipadic-2.7.0-20070801

which can be obtained from

  http://jaist.dl.sourceforge.net/project/mecab/mecab-ipadic/2.7.0-20070801/mecab-ipadic-2.7.0-20070801.tar.gz

===========================================================================
mecab-ipadic-2.7.0-20070801 Notice
===========================================================================

Nara Institute of Science and Technology (NAIST),
the copyright holders, disclaims all warranties with regard to this
software, including all implied warranties of merchantability and
fitness, in no event shall NAIST be liable for
any special, indirect or consequential damages or any damages
whatsoever resulting from loss of use, data or profits, whether in an
action of contract, negligence or other tortuous action, arising out
of or in connection with the use or performance of this software.

A large portion of the dictionary entries
originate from ICOT Free Software.  The following conditions for ICOT
Free Software applies to the current dictionary as well.

Each User may also freely distribute the Program, whether in its
original form or modified, to any third party or parties, PROVIDED
that the provisions of Section 3 ("NO WARRANTY") will ALWAYS appear
on, or be attached to, the Program, which is distributed substantially
in the same form as set out herein and that such intended
distribution, if actually made, will neither violate or otherwise
contravene any of the laws and regulations of the countries having
jurisdiction over the User or the intended distribution itself.

NO WARRANTY

The program was produced on an experimental basis in the course of the
research and development conducted during the project and is provided
to users as so produced on an experimental basis.  Accordingly, the
program is provided without any warranty whatsoever, whether express,
implied, statutory or otherwise.  The term "warranty" used herein
includes, but is not limited to, any warranty of the quality,
performance, merchantability and fitness for a particular purpose of
the program and the nonexistence of any infringement or violation of
any right of any third party.

Each user of the program will agree and understand, and be deemed to
have agreed and understood, that there is no warranty whatsoever for
the program and, accordingly, the entire risk arising from or
otherwise connected with the program is assumed by the user.

Therefore, neither ICOT, the copyright holder, or any other
organization that participated in or was otherwise related to the
development of the program and their respective officials, directors,
officers and other employees shall be held liable for any and all
damages, including, without limitation, general, special, incidental
and consequential damages, arising out of or otherwise in connection
with the use or inability to use the program or any product, material
or result produced or otherwise obtained by using the program,
regardless of whether they have been advised of, or otherwise had
knowledge of, the possibility of such damages at any time during the
project or thereafter.  Each user will be deemed to have agreed to the
foregoing by his or her commencement of use of the program.  The term
"use" as used herein includes, but is not limited to, the use,
modification, copying and distribution of the program and the
production of secondary products from the program.

In the case where the program, whether in its original form or
modified, was distributed or delivered to or received by a user from
any person, organization or entity other than ICOT, unless it makes or
grants independently of ICOT any specific warranty to the user in
writing, such person, organization or entity, will also be exempted
from and not be held liable to the user for any such damages as noted
above as far as the program is concerned.
```

### lindera-jumandic (mecab-jumandic-7.0-20130310)

```text
===========================================================================
Lindera Morphological Analyzer
===========================================================================

This software includes a binary and/or source version of data from

  mecab-jumandic-7.0-20130310

which can be obtained from

  https://github.com/taku910/mecab/tree/61b90ba6e669dc2d7d533d4a80d206f3b31d52b1/mecab-jumandic

===========================================================================
mecab-jumandic-7.0-20130310 Notice
===========================================================================

Copyright (c) 2005 University of Tokyo
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

3. The name University of Tokyo may not be used to endorse or promote
   products derived from this software without specific prior written
   permission.


THIS SOFTWARE IS PROVIDED BY University of Tokyo ``AS IS'' AND ANY
EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE University of Tokyo BE
LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR
BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY,
WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE
OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN
IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## Other libraries

Rust crates (`Cargo.lock`) and npm packages (`frontend-next/package-lock.json`)
keep their own licenses (mostly MIT/Apache-2.0). They are statically linked
into the server or bundled into the static UI.
