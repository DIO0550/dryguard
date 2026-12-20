package shop;

import java.util.List;

class Examples {
    static int example() {
        return Checkout.checkout() + Total.total(List.of(5), 0.1) + Total.subtotal(List.of(6), 0.2);
    }
}
