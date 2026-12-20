### Custom aspect ratio: plain numbers, decimal comma, thousands separator refused
- The Width and Height boxes of a custom crop ratio take plain positive numbers. A comma works as a decimal point ("1,5" is 1.5) but a thousands separator ("1,000") is no longer read as 1: it is refused with the usual message. Signs, exponents, "inf" and digits of other scripts are refused too.
