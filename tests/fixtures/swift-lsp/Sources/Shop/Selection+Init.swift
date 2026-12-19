extension Selection {
    init<T>(items: [T]) where Value == [T] {
        self.init()
    }

    init<U>(items: [U]) where Value == U? {
        self.init()
    }
}
