# RGB to grayscale in experimental Rue

[gray.ruex](gray.ruex) reads one raw Netpbm P6 image on stdin and writes a P5 image on stdout. A pixel takes three unsigned samples. The output has one sample at the same bit depth. The converter checks the entire image before writing the first output byte, even if only the final blue sample is invalid.

## Try three pixels

From `experiments/contracts`, use the [rebuilt native compiler](../../README.md#rebuild-the-compiler) on x86-64 Linux.

```sh
frontend=/tmp/rue-native/stage3
python3 ruex.py --frontend "$frontend" build applications/ppm/gray.ruex --backend obj -o /tmp/gray
printf 'P6\n3 1\n255\n\377\000\000\000\377\000\000\000\377' | /tmp/gray | od -An -tu1
```

The first 11 numbers spell `P5\n3 1\n255\n`. The last three are the shades of pure red, green and blue, respectively **76, 150 and 29**. To convert a file, run `/tmp/gray < picture.ppm > picture.pgm` and check its exit status.

## Which shade is right?

The rule takes 299 parts red, 587 parts green and 114 parts blue per thousand. Round the result to the nearest whole number, breaking ties upward. It works on the encoded samples directly without a color profile or gamma conversion.

```rue
fn luma(r: u16, g: u16, b: u16) -> u16 no_panic {
    let sum = u32(r) * u32(299) + u32(g) * u32(587) + u32(b) * u32(114);
    u16((sum + u32(500)) / u32(1000))
}
```

For RGB `(0, 0, 250)` the weighted value is exactly 28.5. Changing the rounding term from 500 to 499 leaves every intermediate safely in range. The wrong shade, 28, would pass an arithmetic safety check.

[Luma.lean](Luma.lean) gives the rule independently using quotient and remainder. The theorem `PPM.all_pixels` shows that the [executable Lean evaluator](../../formal/flow/RueFlow/Eval.lean) returns precisely that answer without a trap or output on **all 2⁴⁸ triples of 16-bit samples**. It uses the actual checked semantics for each cast, multiplication, addition, division and local binding. The [recognizer](../../formal/flow/RueFlow/Pins.lean) requires the reviewed signature and body. `PPM.gray_identity` proves a gray pixel keeps its shade. `PPM.gray_bounded` proves channels at or below the declared limit produce an answer within that limit. `PPM.tie_witness` checks the wrong result for the altered function.

Use Python 3.9+ and Lean 4.33.1 with Lake to replay the helper proof and match the source to the reviewed expression. Adding `--frontend "$frontend"` to the Python command also checks the self-hosted compiler's exported tree.

```sh
(cd formal/flow && lake build && lake env lean -DwarningAsError=true ../../applications/ppm/Luma.lean)
python3 formal/flow/check.py applications/ppm/gray.ruex --entry luma --law luma --args '[0,0,250]'
```

The expected result is 29. The proof starts at the recognized function in the formal model. Source extraction, native code generation and the full file converter are outside that theorem.

## Input contract

* The magic number `P6` is followed by whitespace. Width, height and maximum sample value are decimal integers in `1..65535` inclusive. Between fields, accept ASCII whitespace and comments starting with `#` after whitespace and ending with CR or LF. A single whitespace byte after the maximum ends the header. Immediately afterward, a whitespace byte or `#` is a pixel byte.
* The entire header must fit in 255 bytes. The parser uses mutable locals with bounds, including `start <= 255`, and saturates decimal accumulation at the invalid value 65,536. The output keeps the original header byte for byte except for the change from `P6` to `P5`.
* The raster is exactly width × height RGB triples, row by row. Each channel occupies one byte for a maximum up to 255, otherwise two bytes in big-endian order. The same width and byte order apply to grayscale output. The adapter buffers at most 16 MiB of input. The conversion loops use a borrowed slice, with no second image buffer.

| Status | Meaning |
| ---: | --- |
| 0 | Converted the whole image |
| 1 | Runtime or adapter failure |
| 2 | Invalid or overlong header |
| 3 | Wrong raster length, including a second image or trailing bytes |
| 4 | A channel exceeds the declared maximum |

All ten functions declare `no_panic`. This checks modeled arithmetic and index faults, without guaranteeing resources or successful system I/O.

## Reproduce the comparisons

```sh
python3 formal/flow/check.py applications/ppm/gray.ruex --frontend "$frontend" --hex 50360a3120310a3235350a0000fa
python3 applications/ppm/sweep.py --frontend "$frontend" --all-rgb8
```

The first command runs a complete one-pixel image through both Lean interpretations, Python and the two native paths. The output should end in 29. The [flow audit](../../formal/flow/audit_flow.py) compares 114 valid and malformed inputs with the independent format reference.

The [native sweep](sweep.py) uses a regular expression for the header, big-endian unpacking for samples and differences from green to calculate the expected shade. It checks the raw result and exact output bytes through both ELF and assembly. Each backend passed 12,370 framed cases including every single-byte substitution of two small images, every 8-bit red/green pair and every possible 16-bit channel value in each position. Seven more cases exercise the actual CLI, including a 512 × 256 image and its truncated version. The sweep also compiles the rounding mutation and checks that it produces 28.

The optional `--all-rgb8` run sends 256 images of 256 × 256 pixels each through both CLI binaries. Each image fixes red, varies green by row and blue by column. All **16,777,216 8-bit colors** agreed with the reference. This covers all colors at one depth and header shape. Other file combinations remain subject to finite testing.
