Changed

- Extend the protected name list of `page_capture_network`: names for payment card number (`cc-number`, `cardNumber`, `card_no`, `pan`), security code (`cvc`, `cvv`, `csc`, `securityCode`) and expiry (`cc-exp`, `cardExpiry`), and bracketed forms such as `card[number]`. `number`, `exp`, `exp_month` and similar names are covered directly in a card object only: one under a `card` key, or one with a security code key such as `cvc` of its own. Reload the extension to pick up the change (#14496).
